mod args;
mod gen_work;
mod op_handler;
mod tcp_server;
mod utils;

use anyhow::{Result, anyhow, bail};
use args::Args;
use bcrypt::hash;
use clap::Parser;
use duckdb::{Config, Connection, params};
use hedge_rs::*;
use log::*;
use std::{
    fs::{self, OpenOptions},
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc::{Receiver, Sender, channel},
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

    let max_concurrent_queries = args.max_concurrent_queries;
    info!(
        "start: api={}, node={}, lock={}/{}/{}, max_concurrent_queries={}",
        args.api_host_port, args.node_id, args.hedge_db, args.hedge_table, args.hedge_lockname, max_concurrent_queries,
    );

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    ctrlc::set_handler(move || {
        let _ = shutdown_tx.send(true);
    })?;

    let config = build_duckdb_config(&args)?;
    let base_conn = Connection::open_in_memory_with_flags(config)
        .map_err(|e| anyhow!("failed to open DuckDB with configured settings: {e}"))?;
    set_home_directory(&base_conn, &args.db_home_dir)?;
    log_duckdb_settings(&base_conn)?;

    let mut op = vec![];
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

    base_conn.execute("INSTALL httpfs;", params![])?;
    base_conn.execute("LOAD httpfs;", params![])?;

    let mut pass_hash = String::new();
    if args.passwd != "?" {
        pass_hash = hash(args.passwd, 4)?;
    }

    let server = rt.block_on(TcpServer::bind(
        &args.api_host_port,
        base_conn,
        Arc::new(pass_hash),
        max_concurrent_queries,
    ))?;

    rt.block_on(server.run(shutdown_rx));
    rt.shutdown_timeout(Duration::from_secs(5));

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

    Ok(cfg)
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
            db_home_dir: "/tmp".to_string(),
            node_id: "127.0.0.1:0".to_string(),
            hedge_db: "?".to_string(),
            hedge_table: "luna".to_string(),
            hedge_lockname: "luna".to_string(),
            passwd: "?".to_string(),
            max_concurrent_queries: 1,
            memory_limit: None,
            temp_directory: None,
            max_temp_directory_size: None,
            duckdb_threads: None,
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
}
