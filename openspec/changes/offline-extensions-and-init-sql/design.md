# Design

## Context

Recommended implementation order: 2 of 6 (after `duckdb-resource-controls`); see `openspec/ROADMAP.md`.

See `proposal.md` for motivation. Currently `luna/src/main.rs` opens DuckDB with `Connection::open_in_memory()?` and runs:
- `SET home_directory = '<db_home_dir>';`
- `INSTALL httpfs;`
- `LOAD httpfs;`

Running `INSTALL` unconditionally at startup fails in VPCs without egress to `extensions.duckdb.org`, and the `aws` extension needed for IAM `credential_chain` secrets is never loaded. Note that the in-progress `duckdb-resource-controls` change switches `main.rs` to `Connection::open_in_memory_with_flags(config)` using `duckdb::Config`. This change composes cleanly onto the same `duckdb::Config` builder.

## Goals / Non-Goals

**Goals:**
- Allow operators to pick which DuckDB extensions to load and where they live on disk.
- Support strict air-gapped startup (`--offline-extensions`) that never calls `INSTALL` or reaches the network.
- Offer one-flag AWS IAM S3 secret bootstrap (`--s3-credential-chain` and optional `--s3-region`) for EKS IRSA, Pod Identity, and EC2 instance profiles.
- Support running a startup `--init-sql` file once against `base_conn` before accepting clients.
- Pre-install `httpfs` and `aws` into `/opt/luna/extensions` in the Docker image.

**Non-Goals:**
- Managing non-AWS cloud credential chains (GCS/Azure) via dedicated CLI flags (`--init-sql` covers them).
- Hot-reloading extensions or re-running `--init-sql` without restarting Luna.
- Preventing client connections from overriding secrets via SQL (tracked by future ACL work).

## Decisions

### Validate extension identifiers and AWS region strings strictly

Before interpolating extension names into `INSTALL <ext>;` / `LOAD <ext>;` or region strings into `REGION '<region>'`, validate:
- Extension names: non-empty, ASCII alphanumeric plus `_` (matching DuckDB's extension naming convention), trimmed and deduplicated while preserving order.
- AWS region: ASCII alphanumeric plus `-` only, and reject `--s3-region` when `--s3-credential-chain` is `false`.

If `--s3-credential-chain` is enabled, automatically append `httpfs` and `aws` to the deduplicated extension list if not already present.

### Configure `extension_directory` and `autoinstall_known_extensions` on `duckdb::Config`

Apply `extension_directory` (when `--extension-directory` is set) and `autoinstall_known_extensions = "false"` (when `--offline-extensions` is set) through `duckdb::Config::with(...)` before opening `base_conn`. This guarantees DuckDB never attempts an implicit download during `LOAD`, `CREATE SECRET`, or subsequent queries.

*Alternative considered.* Setting `SET autoinstall_known_extensions = false;` after opening the database. Works for later queries, but passing it via `duckdb::Config` ensures consistency from the moment the DB initializes and avoids manual SQL quoting for paths.

### Bootstrap sequence before TCP bind

Run startup initialization in strict order:
1. Parse and validate flags.
2. Build `duckdb::Config` (including `extension_directory`, `autoinstall_known_extensions`, and any flags from `duckdb-resource-controls`) and open `base_conn`.
3. For each extension: if `--offline-extensions` is `false`, run `INSTALL <ext>;`; then run `LOAD <ext>;`.
4. If `--s3-credential-chain` is `true`, execute `CREATE OR REPLACE SECRET luna_s3_default (TYPE s3, PROVIDER credential_chain, REFRESH 'auto', VALIDATION 'none'[, REGION '<region>']);`.
   DuckDB 1.4+ validates secrets eagerly by default (`VALIDATION 'exists'`), which fails startup when no AWS credentials are active yet (such as air-gapped smoke tests or delayed credential injection). Setting `VALIDATION 'none'` allows startup to succeed while `REFRESH 'auto'` ensures rotating EKS IRSA, Pod Identity, and EC2 IMDS credentials refresh automatically at query time.
5. If `--init-sql` is set, read the file with `std::fs::read_to_string` and run `base_conn.execute_batch(&sql)`.
6. Only then bind the TCP listener.

Using `execute_batch` for `--init-sql` allows multi-statement files containing comments, `CREATE SECRET`, `CREATE VIEW`, or `CREATE TABLE` statements.

### Pre-install extensions into `/opt/luna/extensions` in `Dockerfile`

During the runtime stage of `Dockerfile` (after copying `/usr/local/bin/luna`), run a one-shot build-time command or DuckDB CLI/flag invocation to download `httpfs` and `aws` into `/opt/luna/extensions`, verify ownership for the `luna` user, and leave `CMD` backwards-compatible (operators pass `--offline-extensions --extension-directory /opt/luna/extensions` in Kubernetes/EC2).

Note: `Dockerfile` must pass `--target` or match the exact DuckDB version embedded in `luna` (`1.4.3`), so invoking the freshly built `luna` binary itself during build (or using a short build-time `--init-sql` / `INSTALL` step) guarantees ABI compatibility with the bundled DuckDB version.

## Risks / Trade-offs

- **Offline Docker build environments:** Running `INSTALL` inside `Dockerfile` requires outbound network access at image build time (which CI runners have), eliminating it at container runtime (where client VPCs often block egress).
- **Secrets in `--init-sql`:** If operators place static credentials in `--init-sql`, file permissions must be restricted (`0600`) by the deployment manifest or cloud-init. Recommend `--s3-credential-chain` on AWS so no static secrets exist on disk.
- **Interaction with `duckdb-resource-controls`:** Both changes touch `duckdb::Config` construction in `luna/src/main.rs`. Whichever lands second simply appends its `.with(...)` calls to the same helper.
