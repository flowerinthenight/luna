use crate::tcp_server::{EMPTY, OK};
use anyhow::Result;
use duckdb::{
    Connection,
    arrow::{
        array::StringArray,
        datatypes::{DataType, Field, Schema},
        ipc::writer::StreamWriter,
        record_batch::RecordBatch,
    },
    params,
};
use log::warn;
use std::{fmt::Write as _, sync::Arc};
use tokio::sync::mpsc::Sender;

/// Encodes a single-row two-column `(input, error)` status/error Arrow IPC stream.
pub fn encode_status_ipc(input: &str, error: &str) -> Result<Vec<u8>> {
    let err_schema = Arc::new(Schema::new(vec![
        Field::new("input", DataType::Utf8, false),
        Field::new("error", DataType::Utf8, false),
    ]));

    let err_rb = RecordBatch::try_new(
        err_schema.clone(),
        vec![
            Arc::new(StringArray::from(vec![input])),
            Arc::new(StringArray::from(vec![error])),
        ],
    )?;

    let mut sw = StreamWriter::try_new(Vec::new(), &err_schema)?;
    sw.write(&err_rb)?;
    sw.finish()?;
    Ok(sw.into_inner()?)
}

/// Emits a status or error Arrow IPC stream over the response channel.
pub fn proto_write_error(tx: &Sender<Vec<u8>>, input: &str, error: &str) -> Result<()> {
    let bytes = encode_status_ipc(input, error)?;
    let _ = tx.blocking_send(bytes);
    Ok(())
}

/// Outcome returned by statement execution helpers so callers can track SQL
/// errors accurately alongside Arrow IPC batch counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueryOutcome {
    pub count: usize,
    pub failed: bool,
}

/// Executes a statement (`x:`) against the connection and emits `OK` or the DB error.
pub fn proto_duck_execute(conn: &Connection, query: String, tx: &Sender<Vec<u8>>) -> Result<QueryOutcome> {
    match conn.execute(&query, params![]) {
        Err(e) => {
            let mut err = String::new();
            write!(&mut err, "{e}")?;
            proto_write_error(tx, &query, &err)?;
            Ok(QueryOutcome { count: 0, failed: true })
        }
        Ok(n) => {
            proto_write_error(tx, &query, OK)?;
            Ok(QueryOutcome {
                count: n,
                failed: false,
            })
        }
    }
}

/// Runs a query (`q:`) against the connection and incrementally streams Arrow IPC
/// chunks (schema first, then each record batch, then EOS) over `tx`.
pub fn proto_duck_query(conn: &Connection, query: String, tx: &Sender<Vec<u8>>) -> Result<QueryOutcome> {
    let mut stmt = match conn.prepare(&query) {
        Err(e) => {
            let mut err = String::new();
            write!(&mut err, "{e}")?;
            proto_write_error(tx, &query, &err)?;
            return Ok(QueryOutcome { count: 0, failed: true });
        }
        Ok(v) => v,
    };

    let mut iter = match stmt.query_arrow([]) {
        Err(e) => {
            let mut err = String::new();
            write!(&mut err, "{e}")?;
            proto_write_error(tx, &query, &err)?;
            return Ok(QueryOutcome { count: 0, failed: true });
        }
        Ok(v) => v,
    };

    let Some(first) = iter.next() else {
        proto_write_error(tx, &query, EMPTY)?;
        return Ok(QueryOutcome {
            count: 0,
            failed: false,
        });
    };

    let schema = first.schema();
    let mut sw = StreamWriter::try_new(Vec::new(), &schema)?;

    // Flush the schema message immediately.
    let schema_chunk = std::mem::take(sw.get_mut());
    if !schema_chunk.is_empty() && tx.blocking_send(schema_chunk).is_err() {
        return Ok(QueryOutcome {
            count: 0,
            failed: false,
        });
    }

    let mut count = 0usize;
    for rb in std::iter::once(first).chain(iter) {
        if let Err(e) = sw.write(&rb) {
            warn!("Arrow IPC write failed mid-stream: {}", e);
            let _ = sw.finish();
            let eos = std::mem::take(sw.get_mut());
            if !eos.is_empty() {
                let _ = tx.blocking_send(eos);
            }
            return Err(e.into());
        }
        count += 1;

        let batch_chunk = std::mem::take(sw.get_mut());
        if !batch_chunk.is_empty() && tx.blocking_send(batch_chunk).is_err() {
            // Receiver closed (client disconnected); stop producing remaining batches.
            return Ok(QueryOutcome { count, failed: false });
        }
    }

    sw.finish()?;
    let eos_chunk = std::mem::take(sw.get_mut());
    if !eos_chunk.is_empty() {
        let _ = tx.blocking_send(eos_chunk);
    }

    Ok(QueryOutcome { count, failed: false })
}

#[cfg(test)]
mod tests {
    use super::*;
    use duckdb::arrow::ipc::reader::StreamReader;
    use std::io::Cursor;

    #[test]
    fn query_streams_chunk_after_schema_and_after_each_batch() {
        let conn = Connection::open_in_memory().unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Vec<u8>>(64);

        // range(10000) produces multiple DuckDB vector chunks (2048 rows each).
        let handle =
            std::thread::spawn(move || proto_duck_query(&conn, "SELECT * FROM range(10000);".to_string(), &tx));

        let mut chunks = Vec::new();
        while let Some(c) = rx.blocking_recv() {
            chunks.push(c);
        }
        let outcome = handle.join().unwrap().unwrap();
        let batch_count = outcome.count;
        assert!(!outcome.failed);
        assert!(batch_count >= 2, "expected multiple batches, got {batch_count}");
        // Expect at least: 1 schema chunk + batch_count batch chunks + 1 EOS chunk.
        assert_eq!(chunks.len(), batch_count + 2);

        // Reassembling all chunks must form a valid Arrow IPC stream with 10000 rows.
        let combined: Vec<u8> = chunks.into_iter().flatten().collect();
        let reader = StreamReader::try_new(Cursor::new(combined), None).unwrap();
        let total_rows: usize = reader.map(|b| b.unwrap().num_rows()).sum();
        assert_eq!(total_rows, 10_000);
    }

    #[test]
    fn query_returns_early_when_receiver_dropped() {
        let conn = Connection::open_in_memory().unwrap();
        let (tx, rx) = tokio::sync::mpsc::channel::<Vec<u8>>(1);
        drop(rx);

        let res = proto_duck_query(&conn, "SELECT * FROM range(100000);".to_string(), &tx).unwrap();
        assert_eq!(res.count, 0);
        assert!(!res.failed);
    }
}
