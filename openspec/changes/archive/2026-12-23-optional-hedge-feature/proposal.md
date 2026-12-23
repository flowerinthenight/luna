# Proposal

## Why

Luna unconditionally compiles `hedge_rs` (and its transitive `spindle-rs` / Spanner dependencies) even when deployed as a stateless server pool on AWS where `--hedge-db` is unused. Gating `hedge_rs` behind an optional Cargo feature keeps default builds aligned with Luna's committed distributed-routing roadmap while allowing AWS and standalone deployments to produce a smaller, faster-to-compile binary without Spanner dependencies.

## What Changes

Cargo feature gating:
- Define `[features]` in `luna/Cargo.toml` with `default = ["hedge"]` and `hedge = ["dep:hedge_rs"]`, marking `hedge_rs = { workspace = true, optional = true }`.
- Gate `mod op_handler;` and `hedge_rs` startup and shutdown logic in `luna/src/main.rs` behind `#[cfg(feature = "hedge")]`.
- Keep `--node-id`, `--hedge-db`, `--hedge-table`, and `--hedge-lockname` accepted by `clap` in all builds so existing CLI invocations parse consistently, and fail startup with an explicit, actionable error when `--hedge-db` is set to anything other than `?` in a binary compiled without the `hedge` feature.

Container packaging and docs:
- Add an optional `ENABLE_HEDGE` Docker build argument (default `true`) in `Dockerfile` so images can be built with `--build-arg ENABLE_HEDGE=false` for stateless AWS deployments.
- Update `README.md` with build-feature instructions and note the default behavior.

No wire-protocol change and no behavior change for default builds (`cargo build` / `cargo test`).

## Capabilities

### New Capabilities
- `build-features`: Optional compile-time feature gating for `hedge_rs` cluster coordination, keeping `hedge` enabled by default and failing explicitly when cluster flags are passed to a build without `hedge`.

### Modified Capabilities
None. Existing `tcp-api` and `query-execution` requirements are unchanged.

## Impact

Code and packaging:
- `luna/Cargo.toml`: adds `default = ["hedge"]`, `hedge = ["dep:hedge_rs"]`, and marks `hedge_rs` optional.
- `luna/src/main.rs`: wraps `mod op_handler`, `hedge_rs` imports, cluster init, and `mg.close()` in `#[cfg(feature = "hedge")]`, and adds the fail-fast check under `#[cfg(not(feature = "hedge"))]` when `--hedge-db != "?"`.
- `Dockerfile`: adds `ARG ENABLE_HEDGE=true` to toggle `--no-default-features` during `cargo build --release`.
- `.github/workflows/default.yml` (optional task): verifies both default and `--no-default-features` builds in CI.

Dependencies: no new crates added. Builds with `--no-default-features` omit `hedge_rs` and its transitive Spanner dependency tree.

Docs: `README.md` documents building with and without the `hedge` feature.
