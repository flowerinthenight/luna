# Proposal

## Why

Luna currently runs `INSTALL httpfs; LOAD httpfs;` unconditionally against the public internet on every startup, has no built-in way to load the DuckDB `aws` extension or initialize S3 credentials via IAM credential chains, and provides no startup SQL bootstrap hook. In locked-down or air-gapped client VPCs (such as AWS EKS or EC2 deployments), downloading extensions at boot fails or stalls, and forcing every client connection to send static S3 secrets risks credential exposure and extra round trips.

## What Changes

CLI configuration and startup bootstrap:
- Add `--extensions` (comma-separated list of DuckDB extension names to load at startup, defaulting to `httpfs`; e.g., `httpfs,aws`).
- Add `--extension-directory` (optional filesystem path passed to DuckDB's `extension_directory` config before loading extensions).
- Add `--offline-extensions` (boolean flag, default `false`); when enabled, Luna disables `autoinstall_known_extensions`, runs `LOAD <ext>;` only without calling `INSTALL`, and exits non-zero if any requested extension is missing locally.
- Add `--init-sql` (optional path to a `.sql` file executed against `base_conn` after extensions load and before binding the TCP listener, failing startup cleanly on read or SQL errors).
- Add `--s3-credential-chain` (boolean flag, default `false`) and `--s3-region` (optional AWS region string); when `--s3-credential-chain` is enabled, Luna ensures both `httpfs` and `aws` extensions are loaded and creates a default database-wide S3 secret using DuckDB's `credential_chain` provider so EKS IRSA, Pod Identity, and EC2 instance profiles work out of the box.

Container packaging, scripts, and docs:
- Update `Dockerfile` to pre-install `httpfs` and `aws` into `/opt/luna/extensions` during image build so containers can boot air-gapped with `--offline-extensions --extension-directory /opt/luna/extensions`.
- Update `luna/scripts/startup-aws-asg.sh` to support passing the new extension, offline, S3 credential-chain, and init-SQL flags via configuration variables.
- Update `README.md` with the new flags, air-gapped container usage, and AWS IAM credential-chain examples.

Compatible with `duckdb-resource-controls` (both configure `duckdb::Config` during database open in `luna/src/main.rs`). No wire-protocol change; `luna-go` and `lunactl` continue to work unmodified.

## Capabilities

### New Capabilities
- `extension-and-secret-bootstrap`: Startup control over DuckDB extension selection, extension directory, offline loading without network access, AWS S3 IAM credential-chain secret bootstrap, and init-SQL execution.

### Modified Capabilities
None. Existing `tcp-api`, `query-execution`, and `resource-controls` requirements are unchanged.

## Impact

Code and packaging:
- `luna/src/args.rs`: adds `--extensions`, `--extension-directory`, `--offline-extensions`, `--init-sql`, `--s3-credential-chain`, and `--s3-region`.
- `luna/src/main.rs`: validates flags, configures `extension_directory` and `autoinstall_known_extensions` on `duckdb::Config`, loads extensions, bootstraps the optional S3 credential-chain secret, and runs `--init-sql` before binding the TCP listener.
- `Dockerfile`: pre-installs `httpfs` and `aws` into `/opt/luna/extensions` during build and sets appropriate ownership for the non-root `luna` user.
- `luna/scripts/startup-aws-asg.sh`: exposes optional extension and S3 bootstrap flags.
- `luna/tests/tcp_server_tests.rs`: adds unit and integration tests covering offline failure on missing extensions, extension-directory lookup, `--init-sql` execution and failure handling, and S3 secret creation.

Dependencies: none for the Rust binary. The Docker image build downloads the DuckDB `httpfs` and `aws` extensions at build time rather than runtime.

Docs: `README.md` flags table and AWS/container deployment sections gain documentation for the new bootstrap options.
