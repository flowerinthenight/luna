# extension-and-secret-bootstrap Specification

## Purpose

Defines startup bootstrap behavior for DuckDB extensions and initial SQL configuration in Luna, including local extension directories, air-gapped offline loading, AWS S3 IAM credential-chain setup, and custom initialization scripts.

## Requirements

### Requirement: Configurable extension list and directory

The server SHALL expose `--extensions` (comma-separated DuckDB extension names, defaulting to `httpfs`) and optional `--extension-directory` command line flags, and SHALL configure DuckDB's `extension_directory` before loading any extensions.

#### Scenario: Default extension loaded

- **WHEN** the server starts without `--extensions`
- **THEN** Luna loads the `httpfs` extension before binding the TCP listener

#### Scenario: Multiple extensions loaded from custom directory

- **WHEN** the server starts with `--extensions httpfs,aws` and `--extension-directory /opt/luna/extensions`
- **THEN** DuckDB is configured with `extension_directory` set to `/opt/luna/extensions`
- **AND** Luna loads both `httpfs` and `aws` before binding the TCP listener

#### Scenario: Empty or invalid extension name rejected

- **WHEN** the server starts with an invalid extension identifier (such as containing whitespace, quotes, or semicolons)
- **THEN** the server logs a clear error and exits with a non-zero status without binding the TCP listener

### Requirement: Offline extension loading mode

The server SHALL expose an `--offline-extensions` boolean flag (defaulting to `false`). When enabled, Luna SHALL disable automatic extension installation, SHALL NOT invoke `INSTALL`, and SHALL only run `LOAD` for each configured extension.

#### Scenario: Pre-installed extension loads offline

- **WHEN** the server starts with `--offline-extensions` and `--extension-directory <dir>` containing the requested extension files
- **THEN** Luna loads the extensions locally without making network requests
- **AND** starts normally

#### Scenario: Missing extension fails fast in offline mode

- **WHEN** the server starts with `--offline-extensions` and a requested extension is not present in the extension directory
- **THEN** the server logs an error naming the missing extension and exits with a non-zero status without attempting a network download or binding the TCP listener

#### Scenario: Online mode preserves install-then-load behavior

- **WHEN** the server starts without `--offline-extensions`
- **THEN** Luna installs (if needed) and loads each configured extension as before

### Requirement: AWS S3 credential-chain secret bootstrap

The server SHALL expose `--s3-credential-chain` (boolean flag, defaulting to `false`) and optional `--s3-region` command line flags. When `--s3-credential-chain` is enabled, Luna SHALL ensure both `httpfs` and `aws` are loaded and SHALL create a database-wide S3 secret using DuckDB's `credential_chain` provider before binding the TCP listener.

#### Scenario: Credential-chain secret created with region

- **WHEN** the server starts with `--s3-credential-chain` and `--s3-region ap-southeast-5`
- **THEN** both `httpfs` and `aws` are loaded even if omitted from `--extensions`
- **AND** a default S3 secret named `luna_s3_default` with `PROVIDER credential_chain` and `REGION 'ap-southeast-5'` is created on the database instance
- **AND** all client connections inherit that secret

#### Scenario: Region flag rejected without credential chain

- **WHEN** the server starts with `--s3-region ap-southeast-5` without `--s3-credential-chain`
- **THEN** the server logs a clear error and exits with a non-zero status

#### Scenario: Invalid region value rejected

- **WHEN** the server starts with `--s3-credential-chain` and an `--s3-region` containing characters outside letters, digits, and hyphens
- **THEN** the server logs a clear error and exits with a non-zero status without executing SQL

### Requirement: Startup initialization SQL file

The server SHALL expose an optional `--init-sql` command line flag accepting a filesystem path to a SQL script. When provided, Luna SHALL read and execute the script against the base DuckDB connection after extensions and any S3 secret are configured, and before binding the TCP listener.

#### Scenario: Valid init SQL runs before accepting clients

- **WHEN** the server starts with `--init-sql <path>` defining a persistent table or view
- **THEN** the SQL runs once during startup
- **AND** the first client connection immediately sees the created object

#### Scenario: Unreadable or failing init SQL aborts startup

- **WHEN** the server starts with `--init-sql <path>` where the file is missing, unreadable, or contains failing SQL
- **THEN** the server logs the error and exits with a non-zero status without binding the TCP listener
