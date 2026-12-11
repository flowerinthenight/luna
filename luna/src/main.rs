mod args;
mod gen_work;
mod op_handler;
mod tcp_server;
mod utils;

use anyhow::{Result, anyhow};
use args::Args;
use bcrypt::hash;
use clap::Parser;
use duckdb::{Connection, params};
use hedge_rs::*;
use log::*;
use std::{
    fmt::Write as _,
    sync::{
        Arc, Mutex,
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

    let base_conn = Connection::open_in_memory()?;
    let mut set_home_dir = String::new();
    write!(&mut set_home_dir, "SET home_directory = '{}';", args.db_home_dir)?;
    base_conn.execute(&set_home_dir, params![])?;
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

/// Anything goes here.
fn scratch() -> Result<()> {
    let s_line = String::from("zero;one;two;three;four;five;six;seven;eight;nine;ten;");
    s_line.split(';').for_each(|s| info!("{}", s));
    Ok(())
}
