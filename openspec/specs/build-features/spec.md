# build-features Specification

## Purpose

Defines compile-time Cargo feature gating for optional `hedge_rs` cluster coordination in Luna so default builds retain distributed-routing support while standalone builds can omit `hedge_rs` and its Spanner dependencies.

## Requirements

### Requirement: Default-enabled hedge Cargo feature

The `luna` crate SHALL define a `hedge` Cargo feature enabled by default (`default = ["hedge"]`) that gates `hedge_rs` and `op_handler.rs`. Default builds (`cargo build` and `cargo test`) SHALL continue to include `hedge_rs` behavior unchanged.

#### Scenario: Default build includes hedge

- **WHEN** Luna is built with default Cargo features
- **THEN** `hedge_rs` cluster initialization and shutdown behave identically to before

#### Scenario: No-default-features build excludes hedge_rs

- **WHEN** Luna is built with `cargo build --no-default-features`
- **THEN** compilation succeeds cleanly
- **AND** `hedge_rs` does not appear in `cargo tree --no-default-features`

### Requirement: Explicit error when hedge flags require disabled feature

A binary compiled without the `hedge` feature SHALL continue to accept `--node-id`, `--hedge-db`, `--hedge-table`, and `--hedge-lockname` during CLI parsing, and SHALL fail startup with a clear error and non-zero exit if `--hedge-db` is set to any value other than `?`.

#### Scenario: Standalone startup without hedge-db succeeds

- **WHEN** a binary built with `--no-default-features` starts without `--hedge-db` (or with `--hedge-db ?`)
- **THEN** the server starts and serves queries normally

#### Scenario: Passing hedge-db fails explicitly

- **WHEN** a binary built with `--no-default-features` starts with `--hedge-db projects/p/instances/i/databases/db`
- **THEN** the server logs an error stating it was compiled without the `hedge` feature and exits with a non-zero status
