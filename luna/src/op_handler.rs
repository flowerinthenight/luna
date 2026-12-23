use std::time::Duration;

use anyhow::Result;
use hedge_rs::Op;
use log::info;

pub fn build_op(id: String, db: String, table: String, lockname: String) -> Result<Op> {
    let id_cb = id.clone();
    let id_ldr = id.clone();
    let id_bc = id.clone();

    let op = Op::builder()
        .id(id)
        .db(db)
        .table(table)
        .name(lockname)
        .duration(10)
        .sync_interval(Duration::from_secs(5))
        .leader_callback(move |_, state| {
            info!("[{id_cb}] leader={} token={}", state.leader, state.token);
        })
        .leader_handler(move |msg| {
            let id = id_ldr.clone();
            async move {
                let msg_s = String::from_utf8_lossy(&msg);
                info!("[send()] received: {msg_s}");
                Ok(format!("echo '{msg_s}' from leader:{id}").into_bytes())
            }
        })
        .broadcast_handler(move |msg| {
            let id = id_bc.clone();
            async move {
                let msg_s = String::from_utf8_lossy(&msg);
                info!("[broadcast()] received: {msg_s}");
                Ok(format!("echo '{msg_s}' from {id}").into_bytes())
            }
        })
        .build()?;

    Ok(op)
}
