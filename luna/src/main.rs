mod args;
mod gen_work;
mod health_server;
mod metrics;
#[cfg(feature = "hedge")]
mod op_handler;
mod tcp_server;
mod tls;
mod utils;

use anyhow::{Result, anyhow, bail};
use args::Args;
use bcrypt::hash;
use clap::Parser;
use duckdb::{Config, Connection, params};
use health_server::HealthServer;
#[cfg(feature = "hedge")]
use hedge_rs::*;
use log::*;
use metrics::ServerMetrics;
#[cfg(feature = "hedge")]
use std::sync::{
    Mutex,
    mpsc::{Receiver, Sender, channel},
};
use std::{
    fs::{self, OpenOptions},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tcp_server::TcpServer;
use tokio::{runtime::Builder, sync::watch};

#[macro_use(defer)]
extern crate scopeguard;

/// Extra blocking-pool threads above `--max-concurrent-queries` for bcrypt
/// verification and non-query blocking tasks.
const BLOCKING_POOL_HEADROOM: usize = 16;

fn main() -> Result<()> {
    env_logger::init();
    let args = Args::parse();

    if args.scratch != "?" {
        return scratch();
    }

    #[cfg(not(feature = "hedge"))]
    if args.hedge_db != "?" {
        bail!("--hedge-db requires a build compiled with the 'hedge' Cargo feature");
    }

    let max_concurrent_queries = args.max_concurrent_queries;
    info!(
        "start: api={}, node={}, lock={}/{}/{}, max_concurrent_queries={}",
        args.api_host_port, args.node_id, args.hedge_db, args.hedge_table, args.hedge_lockname, max_concurrent_queries,
    );

    let extensions = parse_extensions(&args.extensions, args.s3_credential_chain)?;
    let s3_region = validate_s3_config(args.s3_credential_chain, args.s3_region.as_deref())?;
    let tls_acceptor = tls::build_tls_acceptor(
        args.tls_cert.as_deref(),
        args.tls_key.as_deref(),
        args.tls_client_ca.as_deref(),
    )?;
    if tls_acceptor.is_some() {
        if args.tls_client_ca.is_some() {
            info!("tls enabled (mutual TLS)");
        } else {
            info!("tls enabled (server authentication)");
        }
    } else {
        info!("tls disabled (plaintext mode)");
    }

    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    let config = build_duckdb_config(&args)?;
    let base_conn = Connection::open_in_memory_with_flags(config)
        .map_err(|e| anyhow!("failed to open DuckDB with configured settings: {e}"))?;
    set_home_directory(&base_conn, &args.db_home_dir)?;
    log_duckdb_settings(&base_conn)?;

    load_extensions(&base_conn, &extensions, args.offline_extensions)?;
    info!(
        "duckdb extensions loaded: {:?} (offline={})",
        extensions, args.offline_extensions
    );

    if args.s3_credential_chain {
        let secret_sql = build_s3_secret_sql(s3_region.as_deref());
        base_conn
            .execute(&secret_sql, params![])
            .map_err(|e| anyhow!("failed to create S3 credential_chain secret: {e}"))?;
        info!(
            "configured S3 credential_chain secret luna_s3_default (region={:?})",
            s3_region
        );
    }

    if let Some(ref init_sql_path) = args.init_sql {
        run_init_sql(&base_conn, init_sql_path)?;
        info!("executed init SQL from '{init_sql_path}'");
    }

    let metrics_conn = base_conn
        .try_clone()
        .map_err(|e| anyhow!("failed to clone DuckDB connection for metrics: {e}"))?;
    let metrics = Arc::new(ServerMetrics::new(max_concurrent_queries, Some(metrics_conn)));
    let shutdown_metrics = metrics.clone();
    ctrlc::set_handler(move || {
        shutdown_metrics.set_ready(false);
        let _ = shutdown_tx.send(true);
    })?;

    #[cfg(feature = "hedge")]
    let mut op = vec![];
    #[cfg(feature = "hedge")]
    if args.hedge_db != "?" {
        let (tx_comms, rx_comms): (Sender<Comms>, Receiver<Comms>) = channel();
        op = vec![Arc::new(Mutex::new(
            OpBuilder::new()
                .id(args.node_id.clone())
                .db(args.hedge_db)
                .table(args.hedge_table)
                .name(args.hedge_lockname)
                .lease_ms(3_000)
                .tx_comms(Some(tx_comms.clone()))
                .build(),
        ))];

        {
            let mut mg = match op[0].lock() {
                Err(e) => return Err(anyhow!("{e}")),
                Ok(v) => v,
            };

            mg.run()?;
        }

        op_handler::run(args.node_id.clone(), rx_comms);
    }

    let rt = Builder::new_multi_thread()
        .max_blocking_threads(max_concurrent_queries + BLOCKING_POOL_HEADROOM)
        .enable_all()
        .build()?;

    let mut pass_hash = String::new();
    if args.passwd != "?" {
        pass_hash = hash(args.passwd, 4)?;
    }

    let query_timeout = args.query_timeout.map(|secs| Duration::from_secs(secs as u64));

    let (health_shutdown_tx, health_shutdown_rx) = watch::channel(false);
    let health_handle = if args.health_host_port != "?" {
        let health_server = rt.block_on(HealthServer::bind(&args.health_host_port, metrics.clone()))?;
        Some(rt.spawn(health_server.run(health_shutdown_rx)))
    } else {
        None
    };

    let server = rt.block_on(TcpServer::bind(
        &args.api_host_port,
        base_conn,
        Arc::new(pass_hash),
        max_concurrent_queries,
        query_timeout,
        metrics.clone(),
        tls_acceptor,
    ))?;

    if !*shutdown_rx.borrow() {
        metrics.set_ready(true);
    }

    rt.block_on(server.run(shutdown_rx));
    metrics.set_ready(false);

    if let Some(handle) = health_handle {
        // Keep /readyz returning 503 and /healthz returning 200 while in-flight queries drain.
        rt.block_on(async {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            while metrics.in_flight_queries() > 0 && tokio::time::Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            let _ = health_shutdown_tx.send(true);
            let _ = handle.await;
        });
    }
    rt.shutdown_timeout(Duration::from_secs(5));

    #[cfg(feature = "hedge")]
    if !op.is_empty() {
        let mut mg = match op[0].lock() {
            Err(e) => return Err(anyhow!("{e}")),
            Ok(v) => v,
        };

        mg.close();
    }

    Ok(())
}

static PROBE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Validates that `path` is usable as DuckDB's spill directory: rejects empty
/// strings and existing non-directory paths, creates missing nested directories,
/// and probes writability with a temporary sentinel file.
fn prepare_temp_directory(path: &str) -> Result<()> {
    if path.trim().is_empty() {
        bail!("--temp-directory cannot be empty");
    }

    let dir = Path::new(path);
    if dir.exists() && !dir.is_dir() {
        bail!("--temp-directory '{path}' exists and is not a directory");
    }

    fs::create_dir_all(dir).map_err(|e| anyhow!("failed to create --temp-directory '{path}': {e}"))?;

    let seq = PROBE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let probe_path = dir.join(format!(".luna-write-probe-{}-{seq}", std::process::id()));
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe_path)
        .map_err(|e| anyhow!("--temp-directory '{path}' is not writable: {e}"))?;
    drop(file);
    fs::remove_file(&probe_path)
        .map_err(|e| anyhow!("failed to remove write probe in --temp-directory '{path}': {e}"))?;

    Ok(())
}

/// Builds a `duckdb::Config` from CLI flags so global resource settings are
/// validated and applied at database open time. `home_directory` is applied
/// separately via `set_home_directory` because DuckDB 1.4.3 registers it as a
/// local client-context setting (`DUCKDB_LOCAL`) rejected by `duckdb_set_config`.
fn build_duckdb_config(args: &Args) -> Result<Config> {
    let mut cfg = Config::default();

    if let Some(ref limit) = args.memory_limit {
        cfg = cfg.with("memory_limit", limit)?;
    }

    if let Some(ref temp_dir) = args.temp_directory {
        prepare_temp_directory(temp_dir)?;
        cfg = cfg.with("temp_directory", temp_dir)?;
    }

    if let Some(ref max_temp) = args.max_temp_directory_size {
        cfg = cfg.with("max_temp_directory_size", max_temp)?;
    }

    if let Some(threads) = args.duckdb_threads {
        cfg = cfg.with("threads", threads.to_string())?;
    }

    if let Some(ref ext_dir) = args.extension_directory {
        if ext_dir.trim().is_empty() {
            bail!("--extension-directory cannot be empty");
        }
        cfg = cfg.with("extension_directory", ext_dir)?;
    }

    if args.offline_extensions {
        cfg = cfg.with("autoinstall_known_extensions", "false")?;
    }

    Ok(cfg)
}

/// Parses and deduplicates a comma-separated DuckDB extension list while
/// rejecting empty entries and unsafe identifier characters. When
/// `s3_credential_chain` is true, `httpfs` and `aws` are appended if absent.
fn parse_extensions(raw: &str, s3_credential_chain: bool) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for part in raw.split(',') {
        let ext = part.trim();
        if ext.is_empty() {
            bail!("--extensions contains an empty extension name");
        }
        if !ext.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            bail!("invalid extension name '{ext}': only ASCII letters, digits, and underscores are allowed");
        }
        if !out.iter().any(|existing: &String| existing == ext) {
            out.push(ext.to_string());
        }
    }

    if s3_credential_chain {
        for required in ["httpfs", "aws"] {
            if !out.iter().any(|existing| existing == required) {
                out.push(required.to_string());
            }
        }
    }

    Ok(out)
}

/// Validates `--s3-region` against `--s3-credential-chain` and ensures region
/// values contain only ASCII letters, digits, and hyphens.
fn validate_s3_config(s3_credential_chain: bool, s3_region: Option<&str>) -> Result<Option<String>> {
    if !s3_credential_chain {
        if s3_region.is_some() {
            bail!("--s3-region requires --s3-credential-chain");
        }
        return Ok(None);
    }

    match s3_region {
        None => Ok(None),
        Some(region) => {
            if region.is_empty() || !region.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
                bail!("invalid --s3-region '{region}': only ASCII letters, digits, and hyphens are allowed");
            }
            Ok(Some(region.to_string()))
        }
    }
}

/// Builds the SQL statement creating the database-wide default S3 secret backed
/// by DuckDB's AWS `credential_chain` provider. Uses `REFRESH 'auto'` for
/// rotating IAM credentials and `VALIDATION 'none'` so startup succeeds even
/// when credentials are not yet active or reachable at boot time.
fn build_s3_secret_sql(region: Option<&str>) -> String {
    match region {
        Some(r) => format!(
            "CREATE OR REPLACE SECRET luna_s3_default (TYPE s3, PROVIDER credential_chain, REFRESH 'auto', VALIDATION 'none', REGION '{r}');"
        ),
        None => "CREATE OR REPLACE SECRET luna_s3_default (TYPE s3, PROVIDER credential_chain, REFRESH 'auto', VALIDATION 'none');".to_string(),
    }
}

/// Installs (unless `offline` is true) and loads each configured DuckDB extension.
fn load_extensions(conn: &Connection, extensions: &[String], offline: bool) -> Result<()> {
    for ext in extensions {
        if !offline {
            conn.execute(&format!("INSTALL {ext};"), params![])
                .map_err(|e| anyhow!("failed to install DuckDB extension '{ext}': {e}"))?;
        }
        conn.execute(&format!("LOAD {ext};"), params![])
            .map_err(|e| anyhow!("failed to load DuckDB extension '{ext}': {e}"))?;
    }
    Ok(())
}

/// Reads a SQL script from disk and runs it against `conn` as a single batch.
fn run_init_sql(conn: &Connection, path: &str) -> Result<()> {
    if path.trim().is_empty() {
        bail!("--init-sql path cannot be empty");
    }
    let sql = fs::read_to_string(path).map_err(|e| anyhow!("failed to read --init-sql file '{path}': {e}"))?;
    conn.execute_batch(&sql)
        .map_err(|e| anyhow!("failed to execute --init-sql file '{path}': {e}"))?;
    Ok(())
}

/// Applies `--db-home-dir` via `SET home_directory` with single-quote escaping.
fn set_home_directory(conn: &Connection, dir: &str) -> Result<()> {
    let escaped = dir.replace('\'', "''");
    conn.execute(&format!("SET home_directory = '{escaped}';"), params![])
        .map_err(|e| anyhow!("failed to set home_directory '{dir}': {e}"))?;
    Ok(())
}

fn log_duckdb_settings(conn: &Connection) -> Result<()> {
    let (memory_limit, temp_directory, max_temp_directory_size, threads): (String, String, String, String) = conn
        .query_row(
            "SELECT \
                CAST(current_setting('memory_limit') AS VARCHAR), \
                CAST(current_setting('temp_directory') AS VARCHAR), \
                CAST(current_setting('max_temp_directory_size') AS VARCHAR), \
                CAST(current_setting('threads') AS VARCHAR);",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )?;

    info!(
        "duckdb settings: memory_limit={}, temp_directory={}, max_temp_directory_size={}, threads={}",
        memory_limit, temp_directory, max_temp_directory_size, threads
    );
    Ok(())
}

/// Anything goes here.
fn scratch() -> Result<()> {
    let s_line = String::from("zero;one;two;three;four;five;six;seven;eight;nine;ten;");
    s_line.split(';').for_each(|s| info!("{}", s));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn unique_test_path(label: &str) -> PathBuf {
        let seq = PROBE_COUNTER.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("luna-unit-{label}-{}-{seq}", std::process::id()))
    }

    fn base_args() -> Args {
        Args {
            api_host_port: "127.0.0.1:0".to_string(),
            health_host_port: "?".to_string(),
            db_home_dir: "/tmp".to_string(),
            node_id: "127.0.0.1:0".to_string(),
            hedge_db: "?".to_string(),
            hedge_table: "luna".to_string(),
            hedge_lockname: "luna".to_string(),
            passwd: "?".to_string(),
            tls_cert: None,
            tls_key: None,
            tls_client_ca: None,
            max_concurrent_queries: 1,
            query_timeout: None,
            memory_limit: None,
            temp_directory: None,
            max_temp_directory_size: None,
            duckdb_threads: None,
            extensions: "httpfs".to_string(),
            extension_directory: None,
            offline_extensions: false,
            init_sql: None,
            s3_credential_chain: false,
            s3_region: None,
            scratch: "?".to_string(),
        }
    }

    #[test]
    fn prepare_temp_directory_creates_nested_path() {
        let base = unique_test_path("nested");
        let nested = base.join("a").join("b");
        prepare_temp_directory(nested.to_str().unwrap()).expect("should create nested dir");
        assert!(nested.is_dir());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn prepare_temp_directory_rejects_regular_file() {
        let file_path = unique_test_path("file");
        fs::write(&file_path, b"not a dir").expect("create regular file");
        let err = prepare_temp_directory(file_path.to_str().unwrap()).unwrap_err();
        assert!(err.to_string().contains("not a directory"), "unexpected err: {err}");
        let _ = fs::remove_file(&file_path);
    }

    #[cfg(unix)]
    #[test]
    fn prepare_temp_directory_rejects_readonly_dir() {
        use std::os::unix::fs::PermissionsExt;

        let dir = unique_test_path("readonly");
        fs::create_dir_all(&dir).expect("create dir");
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).expect("chmod 0555");

        let res = prepare_temp_directory(dir.to_str().unwrap());

        // Always restore permissions before cleanup.
        let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o755));
        let _ = fs::remove_dir_all(&dir);

        // Skip assertion if running as root (root bypasses 0555).
        if unsafe { libc_geteuid() } != 0 {
            let err = res.expect_err("read-only dir must fail writability probe");
            assert!(err.to_string().contains("not writable"), "unexpected err: {err}");
        }
    }

    #[cfg(unix)]
    unsafe fn libc_geteuid() -> u32 {
        unsafe extern "C" {
            fn geteuid() -> u32;
        }
        unsafe { geteuid() }
    }

    #[test]
    fn build_duckdb_config_applies_valid_settings() {
        let tmp = unique_test_path("cfg-ok");
        let mut args = base_args();
        args.memory_limit = Some("512MiB".to_string());
        args.temp_directory = Some(tmp.to_str().unwrap().to_string());
        args.max_temp_directory_size = Some("2GiB".to_string());
        args.duckdb_threads = Some(2);

        let cfg = build_duckdb_config(&args).expect("build config");
        let conn = Connection::open_in_memory_with_flags(cfg).expect("open db");

        let (mem, temp, max_temp, threads): (String, String, String, String) = conn
            .query_row(
                "SELECT \
                    CAST(current_setting('memory_limit') AS VARCHAR), \
                    CAST(current_setting('temp_directory') AS VARCHAR), \
                    CAST(current_setting('max_temp_directory_size') AS VARCHAR), \
                    CAST(current_setting('threads') AS VARCHAR);",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .expect("query settings");

        assert!(mem.contains("512"), "unexpected memory_limit: {mem}");
        assert_eq!(temp, tmp.to_str().unwrap());
        assert!(max_temp.contains("2"), "unexpected max_temp_directory_size: {max_temp}");
        assert_eq!(threads, "2");

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn set_home_directory_escapes_single_quotes() {
        let conn = Connection::open_in_memory().expect("open db");
        let path = "/tmp/luna's-home";
        set_home_directory(&conn, path).expect("set home_directory with quote");
        let got: String = conn
            .query_row("SELECT current_setting('home_directory');", [], |row| row.get(0))
            .expect("query home_directory");
        assert_eq!(got, path);
    }

    #[test]
    fn build_duckdb_config_rejects_invalid_memory_limit() {
        let mut args = base_args();
        args.memory_limit = Some("not-a-size".to_string());
        let err = build_duckdb_config(&args)
            .and_then(|cfg| Ok(Connection::open_in_memory_with_flags(cfg)?))
            .unwrap_err();
        let msg = err.to_string().to_lowercase();
        assert!(
            msg.contains("memory") || msg.contains("limit") || msg.contains("number") || msg.contains("parse"),
            "unexpected error for invalid memory_limit: {err}"
        );
    }

    #[test]
    fn build_duckdb_config_rejects_invalid_max_temp_directory_size() {
        let mut args = base_args();
        args.max_temp_directory_size = Some("invalid".to_string());
        let err = build_duckdb_config(&args)
            .and_then(|cfg| Ok(Connection::open_in_memory_with_flags(cfg)?))
            .unwrap_err();
        let msg = err.to_string().to_lowercase();
        assert!(
            msg.contains("temp") || msg.contains("size") || msg.contains("number") || msg.contains("parse"),
            "unexpected error for invalid max_temp_directory_size: {err}"
        );
    }

    #[test]
    fn parse_extensions_validates_deduplicates_and_adds_s3_defaults() {
        assert_eq!(parse_extensions("httpfs", false).unwrap(), vec!["httpfs"]);
        assert_eq!(
            parse_extensions(" httpfs , parquet , httpfs , my_ext2 ", false).unwrap(),
            vec!["httpfs", "parquet", "my_ext2"]
        );
        assert_eq!(
            parse_extensions("parquet", true).unwrap(),
            vec!["parquet", "httpfs", "aws"]
        );
        assert_eq!(
            parse_extensions("aws,parquet", true).unwrap(),
            vec!["aws", "parquet", "httpfs"]
        );

        for bad in [
            "",
            "   ",
            "httpfs,",
            ",httpfs",
            "httpfs, ,aws",
            "http fs",
            "httpfs;DROP",
            "http'fs",
            "http-fs",
        ] {
            let err = parse_extensions(bad, false).expect_err(&format!("expected error for {bad:?}"));
            assert!(
                err.to_string().contains("extension"),
                "unexpected error for {bad:?}: {err}"
            );
        }
    }

    #[test]
    fn validate_s3_config_enforces_flag_pairing_and_region_charset() {
        assert_eq!(validate_s3_config(false, None).unwrap(), None);
        assert_eq!(validate_s3_config(true, None).unwrap(), None);
        assert_eq!(
            validate_s3_config(true, Some("ap-southeast-5")).unwrap(),
            Some("ap-southeast-5".to_string())
        );

        let err = validate_s3_config(false, Some("ap-southeast-5")).unwrap_err();
        assert!(
            err.to_string().contains("--s3-credential-chain"),
            "unexpected err: {err}"
        );

        for bad in [
            "",
            "ap_southeast_5",
            "ap-southeast-5; DROP",
            "ap-southeast-5 ",
            "us'east-1",
        ] {
            let err = validate_s3_config(true, Some(bad)).expect_err(&format!("expected error for {bad:?}"));
            assert!(
                err.to_string().contains("--s3-region"),
                "unexpected err for {bad:?}: {err}"
            );
        }
    }

    #[test]
    fn build_s3_secret_sql_formats_with_and_without_region() {
        assert_eq!(
            build_s3_secret_sql(None),
            "CREATE OR REPLACE SECRET luna_s3_default (TYPE s3, PROVIDER credential_chain, REFRESH 'auto', VALIDATION 'none');"
        );
        assert_eq!(
            build_s3_secret_sql(Some("ap-southeast-5")),
            "CREATE OR REPLACE SECRET luna_s3_default (TYPE s3, PROVIDER credential_chain, REFRESH 'auto', VALIDATION 'none', REGION 'ap-southeast-5');"
        );
    }

    #[test]
    fn build_duckdb_config_sets_extension_directory_and_offline_mode() {
        let ext_dir = unique_test_path("ext-dir");
        fs::create_dir_all(&ext_dir).expect("create ext dir");

        let mut args = base_args();
        args.extension_directory = Some(ext_dir.to_str().unwrap().to_string());
        args.offline_extensions = true;

        let cfg = build_duckdb_config(&args).expect("build config");
        let conn = Connection::open_in_memory_with_flags(cfg).expect("open db");

        let (got_dir, autoinstall): (String, String) = conn
            .query_row(
                "SELECT CAST(current_setting('extension_directory') AS VARCHAR), \
                        CAST(current_setting('autoinstall_known_extensions') AS VARCHAR);",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("query extension settings");

        assert_eq!(got_dir, ext_dir.to_str().unwrap());
        assert_eq!(autoinstall, "false");

        let _ = fs::remove_dir_all(&ext_dir);
    }

    #[test]
    fn build_duckdb_config_rejects_empty_extension_directory() {
        let mut args = base_args();
        args.extension_directory = Some("   ".to_string());
        let err = build_duckdb_config(&args).err().expect("expected error");
        assert!(
            err.to_string().contains("--extension-directory"),
            "unexpected err: {err}"
        );
    }

    #[test]
    fn load_extensions_offline_fails_on_missing_extension() {
        let ext_dir = unique_test_path("ext-empty");
        fs::create_dir_all(&ext_dir).expect("create empty ext dir");

        let mut args = base_args();
        args.extension_directory = Some(ext_dir.to_str().unwrap().to_string());
        args.offline_extensions = true;

        let cfg = build_duckdb_config(&args).expect("build config");
        let conn = Connection::open_in_memory_with_flags(cfg).expect("open db");
        let err = load_extensions(&conn, &["httpfs".to_string()], true).unwrap_err();
        assert!(err.to_string().contains("httpfs"), "unexpected err: {err}");

        let _ = fs::remove_dir_all(&ext_dir);
    }

    #[test]
    fn run_init_sql_executes_valid_script_and_reports_errors() {
        let dir = unique_test_path("init-sql");
        fs::create_dir_all(&dir).expect("create dir");
        let good_path = dir.join("good.sql");
        fs::write(
            &good_path,
            "-- bootstrap table\nCREATE TABLE init_t (id INTEGER, label VARCHAR);\nINSERT INTO init_t VALUES (1, 'ok');\n",
        )
        .expect("write good sql");

        let conn = Connection::open_in_memory().expect("open db");
        run_init_sql(&conn, good_path.to_str().unwrap()).expect("run good sql");
        let (id, label): (i32, String) = conn
            .query_row("SELECT id, label FROM init_t;", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .expect("query init_t");
        assert_eq!((id, label.as_str()), (1, "ok"));

        let missing_path = dir.join("missing.sql");
        let err = run_init_sql(&conn, missing_path.to_str().unwrap()).unwrap_err();
        assert!(
            err.to_string().contains("failed to read --init-sql"),
            "unexpected err: {err}"
        );

        let bad_path = dir.join("bad.sql");
        fs::write(&bad_path, "SELECT * FROM nonexistent_init_table;").expect("write bad sql");
        let err = run_init_sql(&conn, bad_path.to_str().unwrap()).unwrap_err();
        assert!(
            err.to_string().contains("failed to execute --init-sql"),
            "unexpected err: {err}"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
