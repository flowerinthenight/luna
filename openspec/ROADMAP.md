# Implementation Roadmap: AWS Readiness

Recommended implementation order for the 6 active OpenSpec changes in `openspec/changes/`, sequenced to minimize merge conflicts and rework and to reach benchmarking milestones as early as possible.

## Order

| Step | Change | Why This Order | Milestone |
| :--- | :--- | :--- | :--- |
| 1 | `duckdb-resource-controls` | Introduces `build_duckdb_config` and switches `luna/src/main.rs` to `Connection::open_in_memory_with_flags(config)`. | - |
| 2 | `offline-extensions-and-init-sql` | Extends the same `build_duckdb_config` helper with `extension_directory` and `autoinstall_known_extensions`, adds `--offline-extensions`, `--s3-credential-chain`, `--s3-region`, and `--init-sql`, and pre-installs `httpfs` and `aws` in `Dockerfile`. | After #1 and #2: ready to deploy on an AWS Malaysia `i4i` node with NVMe spilling and S3 Parquet to benchmark real workloads. |
| 3 | `query-timeout-and-cancellation` | Updates `handle_stream` in `luna/src/tcp_server.rs` with `interrupt_handle()`, timeout handling, disconnect cancellation, and a 1-slot pipelined request buffer, establishing all four query outcomes (`ok`, `error`, `timeout`, and `cancelled`). | - |
| 4 | `http-health-and-metrics` | Instruments `handle_stream` for `/metrics` (wiring all four outcome counters in one pass) and adds `/healthz` and `/readyz`. | After #3 and #4: production-ready for EKS/NLB probes and burst concurrency. |
| 5 | `optional-tls` | Refactors `handle_stream` to be generic over `AsyncRead + AsyncWrite` and adds optional TLS/mTLS after `handle_stream` has settled in #3 and #4. | - |
| 6 | `optional-hedge-feature` | Pure build-size and dependency optimization (`--no-default-features` and `ENABLE_HEDGE=false` in `Dockerfile`); doing it last avoids running dual-feature `clippy` checks while iterating on `main.rs` and `Dockerfile` in #1 through #5. | - |

## Notes

- All 6 changes preserve wire-protocol compatibility with `luna-go` and `lunactl`.
- Changes #1 and #2 both touch `duckdb::Config` setup in `luna/src/main.rs`.
- Changes #3, #4, and #5 all touch `handle_stream` in `luna/src/tcp_server.rs`.
- Changes #2 and #6 both touch `Dockerfile`.
