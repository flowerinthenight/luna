# Design

## Context

Recommended implementation order: 6 of 6 (after `optional-tls`); see `openspec/ROADMAP.md`.

See `proposal.md` for motivation. Distributed query routing via `hedge_rs` is committed roadmap work, so `hedge` must remain enabled by default. At the same time, stateless AWS deployments run multiple independent Luna replicas reading S3 Parquet directly and never set `--hedge-db`. Excluding `hedge_rs` from those builds removes `spindle-rs` and GCP Spanner client crates, shrinking build time and binary size.

Currently `hedge_rs` is referenced in only two source files:
- `luna/src/main.rs` (imports, `args.hedge_db != "?"` startup block, `mg.close()` shutdown block)
- `luna/src/op_handler.rs` (entire file)

## Goals / Non-Goals

**Goals:**
- Gate `hedge_rs` and `op_handler.rs` behind Cargo feature `hedge`, enabled in `default`.
- Keep CLI parsing identical across feature combinations so scripts do not fail with obscure "unexpected argument" errors.
- Fail fast with a clear, actionable message if `--hedge-db` is set in a build without `hedge`.
- Support building stateless Docker images via `--build-arg ENABLE_HEDGE=false`.

**Non-Goals:**
- Changing the default build (`cargo build` still enables `hedge`).
- Replacing `hedge_rs` with `hedge-cb` (if AWS-native clustering is ever needed in Luna, that would be a separate proposal).

## Decisions

### Keep `default = ["hedge"]` in `luna/Cargo.toml`

```toml
[features]
default = ["hedge"]
hedge = ["dep:hedge_rs"]

[dependencies]
hedge_rs = { workspace = true, optional = true }
```

This keeps `cargo build`, `cargo test`, and existing release pipelines 100% unchanged while allowing `--no-default-features` to strip `hedge_rs` cleanly.

### Compile-time gating and explicit runtime error

In `luna/src/main.rs`:
- `#[cfg(feature = "hedge")] mod op_handler;`
- `#[cfg(feature = "hedge")] use hedge_rs::*;`
- Under `#[cfg(not(feature = "hedge"))]`, check early in `main()` (before opening DuckDB or binding ports): if `args.hedge_db != "?"`, return `Err(anyhow!("--hedge-db requires a build compiled with the 'hedge' Cargo feature"))`.
- Keep all four `--node-id`, `--hedge-db`, `--hedge-table`, and `--hedge-lockname` flags defined in `luna/src/args.rs` unconditionally.

*Alternative considered.* Hiding the flags behind `#[cfg(feature = "hedge")]` in `args.rs`. Rejected because an operator who accidentally passes `--hedge-db` gets a generic clap error instead of an explanation of which Cargo feature to enable, and passing `--hedge-db ?` from shared scripts would break.

### Optional Docker build arg

In `Dockerfile`:
```dockerfile
ARG ENABLE_HEDGE=true
RUN if [ "$ENABLE_HEDGE" = "true" ]; then \
      cargo build --release; \
    else \
      cargo build --release --no-default-features; \
    fi
```

Default remains `ENABLE_HEDGE=true` to preserve existing image builds; stateless AWS builds pass `--build-arg ENABLE_HEDGE=false`.

## Risks / Trade-offs

- **Unused import/warning hygiene:** Feature-gating can trigger `unused_imports` or `dead_code` warnings in one configuration but not the other; CI or local verification must run `cargo clippy --all-targets -- -D warnings` both with default features and with `--no-default-features`.
- **Feature drift over time:** Future changes touching `hedge_rs` or `op_handler` must remember to gate under `#[cfg(feature = "hedge")]`. Checking both modes in verification catches regressions immediately.
