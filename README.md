> [!CAUTION]
> **Beta-level software.** Suitable for single-node deployments; CLI flags and wire protocol details may still evolve before v1.0.

[![default](https://github.com/flowerinthenight/luna/actions/workflows/default.yml/badge.svg)](https://github.com/flowerinthenight/luna/actions/workflows/default.yml)

## Overview

**Luna** is an **in-memory**, columnar (OLAP) SQL server for object storage data. Built on [DuckDB](https://duckdb.org/) and [Apache Arrow](https://arrow.apache.org/), it supports  several data sources ([S3](https://aws.amazon.com/s3/), [GCS](https://cloud.google.com/storage?hl=en), [Azure Blob Storage](https://azure.microsoft.com/en-us/products/storage/blobs), local filesystem, etc.), and various data types (CSV, JSON, Parquet, Iceberg, Excel, etc.). It's in-memory by default but it supports spilling to disk for larger-than-memory workloads.

> [!NOTE]
> - Luna's development is supported (and funded) by [Alphaus, Inc.](https://www.alphaus.cloud/en/) as it's also being used internally.
> - At the moment, Luna is tested (and expected) to run on a single machine, although support for distributed clusters is part of the goal in the (near) future.

Available client libraries:

* [`luna-go`](https://github.com/flowerinthenight/luna-go/) - SQL driver for Go

## API specs

A Luna process maintains a single, in-memory database that can be configured through its TCP-based API which is exposed, by default, on port `7688` (can be changed through the `--api-host-port` flag). Requests use a variant of Redis' [RESP](https://redis.io/docs/latest/develop/reference/protocol-spec/) spec, specifically, the [Bulk strings](https://redis.io/docs/latest/develop/reference/protocol-spec/#bulk-strings) representation. Responses, on the other hand, consist of a stream of `RecordBatch` messages, utilizing Arrow's [IPC format](https://arrow.apache.org/docs/format/Columnar.html#format-ipc). This also applies to error messages.

#### [Request]

Requests are encoded as follows (excluding [`AUTH`](#authentication)):

```
$<length>\r\n<data>\r\n
```

- The dollar sign (`$`) as the first byte.
- One or more decimal digits (0..9) as the string's length, in bytes, as an unsigned, base-10 value. The maximum supported frame payload length is 16 MiB (`16,777,216` bytes); frames declaring a larger length are rejected before authentication and the connection is closed.
- The `CRLF` terminator.
- The data.
- A final `CRLF`.

Each TCP connection owns a dedicated DuckDB session for its lifetime. Session-scoped state (open transactions, temporary tables, and session-scoped settings) persists across statements on that connection and is rolled back or cleaned up when the connection closes. Persistent tables and objects are shared across all connections. Responses on a connection are always returned in request order (FIFO).

The `<data>` section is further broken down into the following:

- First 2 bytes - prefix as command type. It can either be `x:` for execute, or `q:` for query statements.
- Remaining bytes - the actual command, mostly in SQL form.

For example, to load CSV files from cloud storage, we will have the following requests:

```sql
-- Setup credentials for GCS access:
$79\r\nx:CREATE OR REPLACE SECRET (TYPE gcs, KEY_ID 'some-key', SECRET 'some-secret');\r\n

-- or S3 access:
$116\r\nx:CREATE OR REPLACE SECRET (
TYPE s3, PROVIDER config, KEY_ID 'some-key', SECRET 'some-secret', REGION 'us-east-1');\r\n

-- Then import some CSV files from GCS:
$138\r\nx:CREATE TABLE tmpcur AS FROM read_csv('gs://bucket/987368816909_2025-08*.csv',
header = true,
union_by_name = true,
files_to_sniff = -1);\r\n

-- or from S3:
$138\r\nx:CREATE TABLE tmpcur AS FROM read_csv('s3://bucket/987368816909_2025-08*.csv',
header = true,
union_by_name = true,
files_to_sniff = -1);\r\n

-- Describe the created table:
$18\r\nq:DESCRIBE tmpcur;\r\n

-- Query data:
$39\r\nq:SELECT uuid, date, payer FROM tmpcur;\r\n
```

#### [Response]

- Error messages will have two fields/columns: `input`, and `error`, with row values containing the input and the resulting error.

```
schema:
  fields: 2
    - input: type=utf8
    - error: type=utf8

record:
  schema:
  fields: 2
    - input: type=utf8
    - error: type=utf8
  rows: 1
  col[0][input]: ["DESCRIBE me;"]
  col[1][error]: ["Catalog Error: Table with name me does not exist!..."]

+--------------+--------------------------------------------------------+
| input        | error                                                  |
+--------------+--------------------------------------------------------+
| DESCRIBE me; | Catalog Error: Table with name me does not exist!      |
|              | Did you mean \"pg_namespace\"?\n\nLINE 1: DESCRIBE me; |
+--------------+--------------------------------------------------------+
```

- Success messages use the same format with `OK` as the value.

```
+---------------------------------------------------------------+-------+
| input                                                         | error |
+---------------------------------------------------------------+-------+
| CREATE TABLE customers AS FROM read_csv('s3://bucket/custo... | OK    |
+---------------------------------------------------------------+-------+
```

- Otherwise, the result will depend on the query result itself.

```
SELECT CustomerId, LastName, FirstName, Email FROM customers;

schema:
  fields: 4
    - CustomerId: type=utf8, nullable
    - LastName: type=utf8, nullable
    - FirstName: type=utf8, nullable
    - Email: type=utf8, nullable

record:
  schema:
  fields: 4
    - CustomerId: type=utf8, nullable
    - LastName: type=utf8, nullable
    - FirstName: type=utf8, nullable
    - Email: type=utf8, nullable
  rows: 1000
  col[0][CustomerId]: ["dE014d010c7ab0c" "2B54172c8b65eC3" ...]
  col[1][LastName]: ["Goodman" "Lane" ...]
  col[2][FirstName]: ["Andrew" "Alvin" ...]
  col[3][Email]: ["marieyates@gomez-spencer.info" "alexandra86@mccoy.com" ...]

+-----------------+----------+-----------+-------------------------------+
| CustomerId      | LastName | FirstName | Email                         |
+-----------------+----------+-----------+-------------------------------+
| dE014d010c7ab0c | Goodman  | Andrew    | marieyates@gomez-spencer.info |
| 2B54172c8b65eC3 | Lane     | Alvin     | alexandra86@mccoy.com         |
| ...             | ...      | ...       | ...                           |
+-----------------+----------+-----------+-------------------------------+
```

## Security

Luna is designed to be accessed by trusted clients inside trusted environments. Exposing Luna directly to the internet or to an environment where untrusted clients can directly access Luna's TCP port is discouraged.

#### [Authentication]

Luna provides instance level authentication by setting the `--passwd` flag. When enabled, Luna will refuse any query by unauthenticated clients. A client can authenticate itself by sending the `AUTH` command followed by the password, then the CRLF terminator.

```
AUTH <password>\r\n
```

Luna's authentication is per connection. Once authenticated, a client can continue sending commands to Luna for the duration of the connection. An invalid authentication will terminate the connection.

The `AUTH` command is sent unencrypted when TLS is disabled. Enable `--tls-cert` and `--tls-key` (and optionally `--tls-client-ca` for mutual TLS) to encrypt `AUTH`, SQL statements, and Arrow IPC responses in transit.

#### [TLS and mutual TLS]

Pass `--tls-cert` and `--tls-key` (PEM files) to terminate TLS on `--api-host-port`. Add `--tls-client-ca` to require and verify client certificates against a CA bundle (mutual TLS):

```sh
# Server-authenticated TLS
luna --api-host-port 0.0.0.0:7688 \
  --tls-cert /etc/luna/server.pem \
  --tls-key /etc/luna/server.key \
  --passwd <password>

# Mutual TLS (mTLS)
luna --api-host-port 0.0.0.0:7688 \
  --tls-cert /etc/luna/server.pem \
  --tls-key /etc/luna/server.key \
  --tls-client-ca /etc/luna/client-ca.pem
```

When all three flags are omitted, Luna listens in plaintext mode as before. Partial flag combinations or unreadable/invalid PEM files abort startup with a non-zero exit before binding the TCP listener. Note that `--health-host-port` stays plain HTTP for in-cluster probes.

## Flags

| Flag | Default | Description |
| --- | --- | --- |
| `--api-host-port` | `0.0.0.0:7688` | TCP API listen address (`host:port`). |
| `--health-host-port` | `?` (disabled) | Optional HTTP/1.1 health, readiness, and Prometheus metrics listen address (`host:port`). |
| `--db-home-dir` | `/tmp` | DuckDB home directory. |
| `--passwd` | `?` (disabled) | Require per-connection `AUTH <password>` when set. |
| `--tls-cert` | none | Optional path to TLS server certificate chain PEM file. |
| `--tls-key` | none | Optional path to TLS server private key PEM file. |
| `--tls-client-ca` | none | Optional path to client CA bundle PEM file for mutual TLS (requires `--tls-cert` and `--tls-key`). |
| `--max-concurrent-queries` | host CPU count | Maximum number of statements executing against DuckDB concurrently. Requests above the limit wait in FIFO order. |
| `--query-timeout` | none | Optional per-statement execution timeout in seconds. Timed-out statements are interrupted and return an error while keeping the connection open if no result bytes have been sent yet. |
| `--memory-limit` | DuckDB default | Optional DuckDB memory limit (for example, `64GB`, `512MiB`, or `80%`). |
| `--temp-directory` | DuckDB default | Optional filesystem directory for DuckDB out-of-core disk spilling. Created if missing and probed for writability at startup. |
| `--max-temp-directory-size` | DuckDB default | Optional cap on DuckDB disk spill usage (for example, `200GB` or `10GiB`). |
| `--duckdb-threads` | DuckDB default | Optional DuckDB internal worker thread count (independent of `--max-concurrent-queries`). |
| `--extensions` | `httpfs` | Comma-separated DuckDB extensions to load at startup. |
| `--extension-directory` | DuckDB default | Optional local directory containing DuckDB extensions. |
| `--offline-extensions` | `false` | Disable automatic extension installation and only `LOAD` local extensions. |
| `--init-sql` | none | Optional path to a SQL file executed at startup before accepting clients. |
| `--s3-credential-chain` | `false` | Create a default S3 secret (`luna_s3_default`) using DuckDB's AWS `credential_chain` provider. Automatically includes `httpfs` and `aws`. |
| `--s3-region` | none | Optional AWS region for `--s3-credential-chain`. |
| `--node-id` | `0.0.0.0:8080` | Node ID (`host:port`) for `hedge-rs`. |
| `--hedge-db` | `?` (disabled) | Optional Spanner database path for `hedge-rs`. |
| `--hedge-table` | `luna` | Optional Spanner lock table for `hedge-rs`. |
| `--hedge-lockname` | `luna` | Optional lock name for `hedge-rs`. |

#### Resource controls and disk spilling guidance

- **Leave RAM headroom:** `--memory-limit` bounds DuckDB's buffer pool, not Rust, Tokio, or Arrow IPC response buffers. On dedicated VMs or containers, set `--memory-limit` to roughly `75%` to `80%` of host RAM rather than `95%`.
- **Spill to local disk:** On large workloads, point `--temp-directory` at a fast local SSD or NVMe mount (avoid `tmpfs`-backed `/tmp`, which consumes RAM) and pair it with `--max-temp-directory-size`.
- **Abrupt termination cleanup:** DuckDB cleans up spill files on normal exit, but a `SIGKILL` mid-query can leave stale files in `--temp-directory`. Point `--temp-directory` at a dedicated ephemeral path and clear it on service restart if needed.
- **Credential note:** `luna/scripts/startup-gcp-mig.sh` supports optional GCE instance metadata attributes (`luna-memory-limit`, `luna-temp-directory`, `luna-max-temp-directory-size`, `luna-max-concurrent-queries`, `luna-duckdb-threads`, and `luna-passwd`). Instance metadata is convenient for VPC-internal testing; prefer Secret Manager for production passwords.

#### Offline extensions, init SQL, and AWS S3 IAM

The Docker image pre-installs `httpfs` and `aws` into `/opt/luna/extensions` for the non-root `luna` user, so containers can start without outbound egress to `extensions.duckdb.org`:

```sh
# Air-gapped container startup (no outbound network)
docker run --rm --network none -p 7688:7688 luna \
  luna --api-host-port 0.0.0.0:7688 \
  --offline-extensions \
  --extension-directory /opt/luna/extensions \
  --s3-credential-chain \
  --s3-region ap-southeast-5
```

- **AWS EKS (IRSA or Pod Identity) and EC2 instance profiles:** Pass `--s3-credential-chain` (and optionally `--s3-region ap-southeast-5`). Luna automatically loads `httpfs` and `aws` and creates the database-wide `luna_s3_default` secret backed by DuckDB's AWS `credential_chain` provider. No static keys are written to disk.
- **Startup initialization SQL:** Pass `--init-sql /path/to/init.sql` to execute a multi-statement SQL file (for example, shared views, tables, or non-AWS secrets) after extensions and any S3 secret are configured, and before the TCP listener binds. Prefer `--s3-credential-chain` on AWS; if `--init-sql` holds static credentials, restrict its permissions to `0600`.
- **AWS ASG script:** `luna/scripts/startup-aws-asg.sh` honors optional environment variables: `LUNA_EXTENSIONS`, `LUNA_EXTENSION_DIRECTORY`, `LUNA_OFFLINE_EXTENSIONS`, `LUNA_S3_CREDENTIAL_CHAIN`, `LUNA_S3_REGION`, and `LUNA_INIT_SQL`.

#### Health probes and Prometheus metrics

When `--health-host-port` is set to a value other than `?` (for example, `0.0.0.0:7689`), Luna starts an HTTP/1.1 observability listener without requiring `AUTH`:

- `GET /healthz`: returns `200 OK` while the process is running.
- `GET /readyz`: returns `200 OK` once DuckDB initialization and the TCP listener bind succeed, and transitions to `503 Service Unavailable` immediately when `SIGINT` or `SIGTERM` is received while in-flight queries drain.
- `GET /metrics`: returns Prometheus exposition text (`Content-Type: text/plain; version=0.0.4`) with `luna_active_connections`, `luna_active_queries`, `luna_queued_queries`, `luna_max_concurrent_queries`, `luna_queries_total{status="ok|error|timeout|cancelled"}`, and `luna_duckdb_memory_bytes`.
- Unknown paths return `404 Not Found`, and non-GET requests to known paths return `405 Method Not Allowed`.

```yaml
livenessProbe:
  httpGet:
    path: /healthz
    port: 7689
  initialDelaySeconds: 5
  periodSeconds: 10
readinessProbe:
  httpGet:
    path: /readyz
    port: 7689
  initialDelaySeconds: 2
  periodSeconds: 5
```

## Build and run (local)

The following guide uses [`lunactl`](https://github.com/flowerinthenight/lunactl/), a test cmdline for Luna. A [sample CSV](./luna/tests/) (copied from [sample-csv-files](https://github.com/datablist/sample-csv-files)) is also included to test filesystem-based data imports.

```sh
# Build binary (includes the optional `hedge` cluster coordination feature by default).
$ cargo build

# Or build a smaller standalone binary without `hedge_rs` / Spanner dependencies (e.g., AWS).
$ cargo build --release --no-default-features

# Run on default port 7688.
$ RUST_LOG=info ./target/debug/luna

# or if password is to be required.
# $ RUST_LOG=info ./target/debug/luna --passwd K6K8bvyD2u

# Install lunactl for testing.
$ brew install flowerinthenight/tap/lunactl

# If password was enabled, add the --pass flag. For ex:
# $ lunactl -p "DESCRIBE customers;" --pass K6K8bvyD2u

# --- Sample for CSV ---

# Import local CSV to luna (newline is for readability only).
$ lunactl -x -p "CREATE TABLE customers AS FROM read_csv(
'{luna-root}/luna/tests/customers-1000.csv', header = true);"

# Describe our newly-created table.
$ lunactl -p "DESCRIBE customers;"

# Query some data.
$ lunactl -p "SELECT CustomerId, Email FROM customers LIMIT 5;"

# --- Sample for Parquet ---

# Import local parquet to luna (newline is for readability only).
$ lunactl -x -p "CREATE TABLE users AS FROM read_parquet(
'{luna-root}/luna/tests/users-1000.parquet');"

# Describe the users table.
$ lunactl -p "DESCRIBE users;"

# Query some data.
$ lunactl -p "SELECT id, email FROM users LIMIT 5;"
```

You can also build and run Luna using Docker and Docker Compose:

```sh
# Build the Docker image (default includes the `hedge` feature)
$ docker build -t luna .

# Or build without `hedge_rs` / Spanner dependencies for standalone or AWS deployments
$ docker build --build-arg ENABLE_HEDGE=false -t luna .

# The provided `docker-compose.yml` sets up Luna
# with persistent data and test data mounted.
$ docker compose up -d

# The server will be available on port 7688

# To stop the server:
$ docker compose down
```

## Running on a GCP MIG

A sample cloud-init [startup script](./luna/scripts/startup-gcp-mig.sh) is provided for spinning up a [Managed Instance Group](https://cloud.google.com/compute/docs/instance-groups#managed_instance_groups) with Luna running as a systemd service.

```bash
# Create a launch template. Update --service-account with
# your own service account. You can update the --machine-type.
$ cd luna/scripts/
$ gcloud compute instance-templates create luna-tmpl \
  --machine-type e2-micro \
  --service-account=name@project.iam.gserviceaccount.com \
  --scopes=cloud-platform \
  --metadata=startup-script=''"$(cat startup-gcp-mig.sh)"''

# Create the MIG. Update {target-region} with actual value.
$ gcloud compute instance-groups managed create luna-mig \
  --template luna-tmpl --size 1 --region {target-region}

# Let's use 'https://github.com/flowerinthenight/g-ssh-cmd'
# to tail the VM logs. This is optional.
$ brew install flowerinthenight/tap/g-ssh-cmd

# Assuming your 'gcloud' cmdline is configured properly.
$ g-ssh-cmd mig luna-mig 'journalctl -f' --project {project}
```

## Running on an AWS ASG

A sample cloud-init [startup script](./luna/scripts/startup-aws-asg.sh) is provided for spinning up an [Auto Scaling Group](https://docs.aws.amazon.com/autoscaling/ec2/userguide/auto-scaling-groups.html) with Luna running as a systemd service.

```sh
# Create a launch template. ImageId here is Amazon Linux, default VPC.
# (Added newlines for readability. Might not run when copied as is.)
# Replace 'keyName' with your own keypair; update 'InstanceType'.
$ cd luna/scripts/
$ aws ec2 create-launch-template \
  --launch-template-name luna-lt \
  --version-description version1 \
  --launch-template-data '
  {
    "UserData":"'"$(cat startup-aws-asg.sh | base64 -w 0)"'",
    "ImageId":"ami-08f0737412a47a5ed",
    "InstanceType":"t2.micro",
    "KeyName":"keyName"
  }'

# Create the single-zone ASG; update {target-zone} with actual value.
$ aws autoscaling create-auto-scaling-group \
  --auto-scaling-group-name luna-asg \
  --launch-template LaunchTemplateName=luna-lt,Version='1' \
  --min-size 1 \
  --max-size 1 \
  --tags Key=Name,Value=luna-asg \
  --availability-zones {target-zone}

# Let's use [https://github.com/flowerinthenight/g-ssh-cmd]
# to tail the VM logs. This is optional.
$ brew install flowerinthenight/tap/g-ssh-cmd

# Assuming your 'aws' cmdline is configured properly.
$ g-ssh-cmd asg luna-asg 'journalctl -f' --key keyName.pem
```

## Todo

- [ ] Client SDK (and samples) for mainstream programming languages
  - [x] SQL driver for Go
- [ ] Authentication, users, and ACLs
  - [x] Simple, server-level password auth
- [ ] Preload data import(s) on startup
- [ ] Watch data source(s) changes
- [ ] Dedicated documentation site
- [ ] Deployment guides and samples
- [x] Release pipeline
- [ ] Proper testing codes
- [ ] Additional testdata for object storage, local, and different file/db types
- [ ] Distributed/cluster support
