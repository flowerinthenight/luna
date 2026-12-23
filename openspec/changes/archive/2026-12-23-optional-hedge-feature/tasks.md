# Tasks

## 1. Cargo feature definition and code gating

- [x] 1.1 Update `luna/Cargo.toml` to define `[features]` with `default = ["hedge"]` and `hedge = ["dep:hedge_rs"]`, and change `hedge_rs` to `hedge_rs = { workspace = true, optional = true }`; verify `cargo metadata --no-deps` shows the new feature cleanly
- [x] 1.2 Gate `mod op_handler;`, `hedge_rs` imports, cluster initialization, and `mg.close()` shutdown in `luna/src/main.rs` behind `#[cfg(feature = "hedge")]`, and add a fail-fast check under `#[cfg(not(feature = "hedge"))]` returning an actionable error if `args.hedge_db != "?"`; verify both `cargo build` and `cargo build --no-default-features` succeed

## 2. Verification of dependency tree and runtime behavior

- [x] 2.1 Verify `cargo tree --no-default-features` does not contain `hedge_rs` or `spindle`, while `cargo tree` (default features) still includes `hedge_rs`
- [x] 2.2 Add a test (or integration check gated appropriately) verifying that a binary compiled with `--no-default-features` starts normally without `--hedge-db` and exits non-zero with a clear message mentioning the `hedge` feature when `--hedge-db` is set to a value other than `?`

## 3. Docker, CI, and docs

- [x] 3.1 Add `ARG ENABLE_HEDGE=true` to `Dockerfile` so `--build-arg ENABLE_HEDGE=false` runs `cargo build --release --no-default-features` while keeping the default image unchanged; verify Dockerfile syntax and both build paths
- [x] 3.2 Update `.github/workflows/default.yml` to check both default features and `--no-default-features` builds (optional CI guard)
- [x] 3.3 Document building with and without the `hedge` feature (and `ENABLE_HEDGE=false` for Docker) in `README.md`

## 4. Final verification

- [x] 4.1 Run `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`, `cargo clippy --all-targets --no-default-features -- -D warnings`, and `cargo test --no-default-features`; verify zero warnings and all tests pass in both configurations
