use crate::{
    gen_work::{encode_status_ipc, proto_duck_execute, proto_duck_query},
    metrics::ServerMetrics,
};
use anyhow::{Result, anyhow};
use bcrypt::verify;
use bytes::BytesMut;
use duckdb::Connection;
use log::*;
use memchr::memmem;
use std::{
    fmt,
    future::Future,
    io,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt},
    net::TcpListener,
    sync::{Semaphore, mpsc, watch},
};
use tokio_rustls::TlsAcceptor;
use tokio_stream::StreamExt;
use tokio_util::codec::{Decoder, FramedRead};

pub const DELIM: &str = "\r\n";
pub const EMPTY: &str = "EMPTY";
pub const AUTH: &str = "AUTH";
pub const OK: &str = "OK";

/// Maximum permitted frame payload length (16 MiB).
pub const MAX_FRAME_LEN: usize = 16 * 1024 * 1024;

/// Maximum header line length for `$<len>\r\n` before rejecting.
const MAX_HEADER_LINE_LEN: usize = 32;

/// Maximum line length for non-`$` lines (such as `AUTH <password>\r\n`).
const MAX_CONTROL_LINE_LEN: usize = 4096;

/// Bounded response channel capacity between `spawn_blocking` and socket writer.
const RESPONSE_CHANNEL_CAP: usize = 4;

/// Maximum time allowed for a per-connection TLS handshake.
const TLS_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, PartialEq, Eq)]
pub enum Request {
    Execute(String),
    Query(String),
    Auth(String),
    UnknownPrefix { prefix: String, input: String },
    Malformed(String),
}

#[derive(Debug)]
pub enum FrameError {
    FrameTooLarge,
    Io(io::Error),
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FrameError::FrameTooLarge => {
                write!(f, "frame exceeds maximum length of {MAX_FRAME_LEN} bytes")
            }
            FrameError::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for FrameError {}

impl From<io::Error> for FrameError {
    fn from(e: io::Error) -> Self {
        FrameError::Io(e)
    }
}

#[derive(Default)]
pub struct FrameDecoder;

impl Decoder for FrameDecoder {
    type Item = Request;
    type Error = FrameError;

    fn decode(&mut self, src: &mut BytesMut) -> std::result::Result<Option<Self::Item>, Self::Error> {
        if src.is_empty() {
            return Ok(None);
        }

        if src[0] == b'$' {
            let Some(crlf_pos) = memmem::find(src, DELIM.as_bytes()) else {
                if src.len() > MAX_HEADER_LINE_LEN {
                    return Err(FrameError::FrameTooLarge);
                }
                return Ok(None);
            };

            let len_slice = &src[1..crlf_pos];
            if !len_slice.is_empty() && len_slice.iter().all(|b| b.is_ascii_digit()) {
                let len_str = std::str::from_utf8(len_slice).map_err(|_| FrameError::FrameTooLarge)?;
                let len = match len_str.parse::<usize>() {
                    Ok(v) if v <= MAX_FRAME_LEN => v,
                    // Overflow or declared length above 16 MiB: reject before reserving.
                    _ => return Err(FrameError::FrameTooLarge),
                };

                if len == 0 {
                    let total = crlf_pos + 2 + 2;
                    if src.len() < total {
                        return Ok(None);
                    }
                    let _ = src.split_to(total);
                    return Ok(Some(Request::Malformed(String::new())));
                }

                let payload_start = crlf_pos + 2;
                let total = payload_start + len + 2;
                if src.len() < total {
                    return Ok(None);
                }

                let frame = src.split_to(total);
                if &frame[total - 2..total] != DELIM.as_bytes() {
                    let raw = String::from_utf8_lossy(&frame[..crlf_pos]).into_owned();
                    return Ok(Some(Request::Malformed(raw)));
                }

                let payload = &frame[payload_start..payload_start + len];
                if payload.len() < 2 {
                    let raw = String::from_utf8_lossy(payload).into_owned();
                    return Ok(Some(Request::Malformed(raw)));
                }

                return match &payload[0..2] {
                    b"x:" => Ok(Some(Request::Execute(
                        String::from_utf8_lossy(&payload[2..]).into_owned(),
                    ))),
                    b"q:" => Ok(Some(Request::Query(
                        String::from_utf8_lossy(&payload[2..]).into_owned(),
                    ))),
                    other => Ok(Some(Request::UnknownPrefix {
                        prefix: String::from_utf8_lossy(other).into_owned(),
                        input: String::from_utf8_lossy(&payload[2..]).into_owned(),
                    })),
                };
            }

            // Starts with '$' but length is missing or non-numeric.
            let line = src.split_to(crlf_pos + 2);
            let raw = String::from_utf8_lossy(&line[..crlf_pos]).into_owned();
            return Ok(Some(Request::Malformed(raw)));
        }

        // Control line (e.g. AUTH <password>\r\n) or malformed non-'$' input.
        let Some(crlf_pos) = memmem::find(src, DELIM.as_bytes()) else {
            if src.len() > MAX_CONTROL_LINE_LEN {
                return Err(FrameError::FrameTooLarge);
            }
            return Ok(None);
        };

        let line = src.split_to(crlf_pos + 2);
        let s = String::from_utf8_lossy(&line[..crlf_pos]);
        let mut parts = s.split_ascii_whitespace();
        if parts.next() == Some(AUTH)
            && let Some(password) = parts.next()
        {
            return Ok(Some(Request::Auth(password.to_string())));
        }

        Ok(Some(Request::Malformed(s.into_owned())))
    }

    fn decode_eof(&mut self, buf: &mut BytesMut) -> std::result::Result<Option<Self::Item>, Self::Error> {
        match self.decode(buf)? {
            Some(frame) => Ok(Some(frame)),
            None => {
                // Clean EOF or client disconnected mid-frame: drop partial bytes cleanly.
                buf.clear();
                Ok(None)
            }
        }
    }
}

pub struct TcpServer {
    listener: TcpListener,
    base_conn: Connection,
    pass_hash: Arc<String>,
    semaphore: Arc<Semaphore>,
    query_timeout: Option<Duration>,
    metrics: Arc<ServerMetrics>,
    tls_acceptor: Option<Arc<TlsAcceptor>>,
}

impl TcpServer {
    pub async fn bind(
        host_port: &str,
        base_conn: Connection,
        pass_hash: Arc<String>,
        max_concurrent_queries: usize,
        query_timeout: Option<Duration>,
        metrics: Arc<ServerMetrics>,
        tls_acceptor: Option<TlsAcceptor>,
    ) -> Result<Self> {
        let listener = TcpListener::bind(host_port)
            .await
            .map_err(|e| anyhow!("failed to bind {host_port}: {e}"))?;
        info!("listening from {}", listener.local_addr()?);

        Ok(TcpServer {
            listener,
            base_conn,
            pass_hash,
            semaphore: Arc::new(Semaphore::new(max_concurrent_queries.max(1))),
            query_timeout,
            metrics,
            tls_acceptor: tls_acceptor.map(Arc::new),
        })
    }

    pub async fn run(self, shutdown: watch::Receiver<bool>) {
        let base_conn = self.base_conn;
        let pass_hash = self.pass_hash;
        let semaphore = self.semaphore;
        let listener = self.listener;
        let query_timeout = self.query_timeout;
        let metrics = self.metrics;
        let tls_acceptor = self.tls_acceptor;

        run_accept_loop(
            || listener.accept(),
            shutdown,
            move |(stream, addr)| {
                let s_addr = addr.to_string();
                info!(">>> connection opened ({})", s_addr);

                let conn = match base_conn.try_clone() {
                    Ok(c) => c,
                    Err(e) => {
                        error!("failed to clone DuckDB connection for {}: {}", s_addr, e);
                        return;
                    }
                };

                let pass_hash = pass_hash.clone();
                let semaphore = semaphore.clone();
                let metrics = metrics.clone();
                let tls_acceptor = tls_acceptor.clone();
                tokio::spawn(async move {
                    if let Some(acceptor) = tls_acceptor {
                        let tls_stream =
                            match tokio::time::timeout(TLS_HANDSHAKE_TIMEOUT, acceptor.accept(stream)).await {
                                Ok(Ok(s)) => s,
                                Ok(Err(e)) => {
                                    warn!("tls handshake failed ({}): {}", s_addr, e);
                                    return;
                                }
                                Err(_) => {
                                    warn!("tls handshake timed out ({})", s_addr);
                                    return;
                                }
                            };
                        if let Err(e) = handle_stream(
                            tls_stream,
                            conn,
                            pass_hash,
                            semaphore,
                            query_timeout,
                            metrics,
                            s_addr.clone(),
                        )
                        .await
                        {
                            warn!("connection error ({}): {}", s_addr, e);
                        }
                    } else if let Err(e) = handle_stream(
                        stream,
                        conn,
                        pass_hash,
                        semaphore,
                        query_timeout,
                        metrics,
                        s_addr.clone(),
                    )
                    .await
                    {
                        warn!("connection error ({}): {}", s_addr, e);
                    }
                });
            },
        )
        .await;
    }
}

async fn run_accept_loop<T, F, Fut, H>(mut accept_fn: F, mut shutdown: watch::Receiver<bool>, mut on_accept: H)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = io::Result<T>>,
    H: FnMut(T),
{
    let mut backoff_ms: u64 = 0;

    loop {
        if *shutdown.borrow() {
            info!("accept loop shutting down");
            break;
        }
        tokio::select! {
            biased;
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    info!("accept loop shutting down");
                    break;
                }
            }
            res = accept_fn() => {
                match res {
                    Ok(item) => {
                        backoff_ms = 0;
                        on_accept(item);
                    }
                    Err(e) => {
                        error!("accept failed: {}", e);
                        backoff_ms = if backoff_ms == 0 { 5 } else { (backoff_ms * 2).min(200) };
                        tokio::select! {
                            biased;
                            changed = shutdown.changed() => {
                                if changed.is_err() || *shutdown.borrow() {
                                    break;
                                }
                            }
                            _ = tokio::time::sleep(Duration::from_millis(backoff_ms)) => {}
                        }
                    }
                }
            }
        }
    }
}

enum DbOp {
    Execute(String),
    Query(String),
}

async fn handle_stream<S>(
    stream: S,
    conn: Connection,
    pass_hash: Arc<String>,
    semaphore: Arc<Semaphore>,
    query_timeout: Option<Duration>,
    metrics: Arc<ServerMetrics>,
    s_addr: String,
) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let _conn_guard = metrics.track_connection();
    let (read_half, mut write_half) = tokio::io::split(stream);
    let mut framed = FramedRead::new(read_half, FrameDecoder);
    let mut authenticated = pass_hash.is_empty();
    let mut conn_slot = Some(conn);
    let mut pending_req: Option<std::result::Result<Request, FrameError>> = None;

    loop {
        let frame_res = match pending_req.take() {
            Some(item) => item,
            None => match framed.next().await {
                Some(item) => item,
                None => break,
            },
        };

        let start = Instant::now();
        defer!(info!("handle_stream/iter took {:?}", start.elapsed()));

        let req = match frame_res {
            Ok(r) => r,
            Err(FrameError::FrameTooLarge) => {
                warn!("frame exceeds maximum length, closing connection ({})", s_addr);
                break;
            }
            Err(FrameError::Io(e)) => {
                warn!("read error ({}): {}", s_addr, e);
                break;
            }
        };

        if !authenticated {
            if let Request::Auth(password) = req {
                info!("checking password...");
                let hash = pass_hash.clone();
                // Run expensive bcrypt verification on blocking pool without taking a query permit.
                let valid = tokio::task::spawn_blocking(move || verify(&password, &hash)).await??;
                if valid {
                    authenticated = true;
                    let bytes = encode_status_ipc(AUTH, OK)?;
                    write_half.write_all(&bytes).await?;
                    info!("{} {}", AUTH, OK);
                    continue;
                }
            }

            let bytes = encode_status_ipc(AUTH, "DENIED")?;
            let _ = write_half.write_all(&bytes).await;
            error!("auth failed, closing connection ({})", s_addr);
            break;
        }

        let op = match req {
            Request::Execute(sql) => {
                info!("payload={:?}", sql);
                DbOp::Execute(sql)
            }
            Request::Query(sql) => {
                info!("payload={:?}", sql);
                DbOp::Query(sql)
            }
            Request::UnknownPrefix { prefix, input } => {
                let err = format!("Unknown prefix [{prefix}]");
                let bytes = encode_status_ipc(&input, &err)?;
                write_half.write_all(&bytes).await?;
                continue;
            }
            Request::Malformed(input) => {
                let bytes = encode_status_ipc(&input, "INVALID INPUT")?;
                write_half.write_all(&bytes).await?;
                continue;
            }
            Request::Auth(_) => {
                let bytes = encode_status_ipc(AUTH, "INVALID INPUT")?;
                write_half.write_all(&bytes).await?;
                continue;
            }
        };

        let queued_guard = metrics.track_queued_query();
        let permit = semaphore.clone().acquire_owned().await?;
        drop(queued_guard);
        let active_guard = metrics.track_active_query();
        let (tx, mut rx) = mpsc::channel::<Vec<u8>>(RESPONSE_CHANNEL_CAP);
        let conn = conn_slot.take().expect("connection present between statements");
        let interrupt_handle = conn.interrupt_handle();
        let sql_for_timeout = match &op {
            DbOp::Execute(sql) | DbOp::Query(sql) => sql.clone(),
        };

        let join = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let _active_guard = active_guard;
            let res = match op {
                DbOp::Execute(sql) => proto_duck_execute(&conn, sql, &tx),
                DbOp::Query(sql) => proto_duck_query(&conn, sql, &tx),
            };
            drop(tx);
            (conn, res)
        });

        let timeout_fut = async {
            match query_timeout {
                Some(dur) => tokio::time::sleep(dur).await,
                None => std::future::pending::<()>().await,
            }
        };
        tokio::pin!(timeout_fut);

        let mut bytes_written: usize = 0;
        let mut disconnected = false;
        let mut timed_out = false;

        loop {
            tokio::select! {
                maybe_chunk = rx.recv() => {
                    match maybe_chunk {
                        Some(chunk) => {
                            if let Err(e) = write_half.write_all(&chunk).await {
                                warn!("write failed ({}): {}", s_addr, e);
                                interrupt_handle.interrupt();
                                disconnected = true;
                                break;
                            }
                            bytes_written += chunk.len();
                        }
                        None => break,
                    }
                }
                _ = &mut timeout_fut => {
                    warn!(
                        "query timed out after {:?} ({}), interrupting",
                        query_timeout.unwrap_or_default(),
                        s_addr
                    );
                    interrupt_handle.interrupt();
                    timed_out = true;
                    break;
                }
                maybe_next = framed.next(), if pending_req.is_none() => {
                    match maybe_next {
                        None => {
                            info!("client disconnected mid-query ({}), interrupting", s_addr);
                            interrupt_handle.interrupt();
                            disconnected = true;
                            break;
                        }
                        Some(Err(FrameError::Io(e))) => {
                            warn!("read error mid-query ({}): {}, interrupting", s_addr, e);
                            interrupt_handle.interrupt();
                            disconnected = true;
                            break;
                        }
                        Some(other) => {
                            // Preserve one pipelined frame (or FrameTooLarge error) for FIFO handling.
                            pending_req = Some(other);
                        }
                    }
                }
            }
        }
        drop(rx);

        if disconnected {
            metrics.record_query_cancelled();
            // Let the blocking task finish unwinding DuckDB and drop `_permit` and `_active_guard`.
            break;
        }

        let (conn, res) = join.await?;
        conn_slot = Some(conn);

        if timed_out {
            metrics.record_query_timeout();
            let secs = query_timeout.map(|d| d.as_secs()).unwrap_or_default();
            if bytes_written == 0 {
                let err_msg = format!("query timed out after {secs}s");
                let bytes = encode_status_ipc(&sql_for_timeout, &err_msg)?;
                if let Err(e) = write_half.write_all(&bytes).await {
                    warn!("write failed after timeout ({}): {}", s_addr, e);
                    break;
                }
                continue;
            }
            warn!(
                "query timed out mid-stream after {secs}s ({}), closing connection",
                s_addr
            );
            break;
        }

        match res {
            Ok(outcome) if !outcome.failed => metrics.record_query_ok(),
            Ok(_) => metrics.record_query_error(),
            Err(e) => {
                metrics.record_query_error();
                warn!("database execution error ({}): {}", s_addr, e);
            }
        }
    }

    info!("<<< connection closed ({})", s_addr);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn decoder_handles_split_frames_and_trailing_bytes() {
        let mut decoder = FrameDecoder;
        let mut buf = BytesMut::from(&b"$12\r\nq:SELE"[..]);
        assert!(decoder.decode(&mut buf).unwrap().is_none());

        buf.extend_from_slice(b"CT 10;\r\n$15\r\nx:DROP");
        let first = decoder.decode(&mut buf).unwrap().unwrap();
        assert_eq!(first, Request::Query("SELECT 10;".to_string()));

        // Partial second frame remains buffered
        assert!(decoder.decode(&mut buf).unwrap().is_none());
        assert_eq!(&buf[..], b"$15\r\nx:DROP");

        buf.extend_from_slice(b" TABLE t;\r\n");
        let second = decoder.decode(&mut buf).unwrap().unwrap();
        assert_eq!(second, Request::Execute("DROP TABLE t;".to_string()));
        assert!(buf.is_empty());
    }

    #[test]
    fn decoder_handles_two_frames_in_one_buffer() {
        let mut decoder = FrameDecoder;
        let mut buf = BytesMut::from(&b"$11\r\nq:SELECT 1;\r\n$11\r\nq:SELECT 2;\r\n"[..]);

        assert_eq!(
            decoder.decode(&mut buf).unwrap(),
            Some(Request::Query("SELECT 1;".to_string()))
        );
        assert_eq!(
            decoder.decode(&mut buf).unwrap(),
            Some(Request::Query("SELECT 2;".to_string()))
        );
        assert_eq!(decoder.decode(&mut buf).unwrap(), None);
    }

    #[test]
    fn decoder_handles_embedded_crlf_and_unknown_prefix() {
        let mut decoder = FrameDecoder;
        let payload = "q:SELECT\r\n1\r\nAS a;";
        let frame = format!("${}\r\n{}\r\n", payload.len(), payload);
        let mut buf = BytesMut::from(frame.as_bytes());
        assert_eq!(
            decoder.decode(&mut buf).unwrap(),
            Some(Request::Query("SELECT\r\n1\r\nAS a;".to_string()))
        );

        let mut buf = BytesMut::from(&b"$11\r\nz:SELECT 1;\r\n"[..]);
        assert_eq!(
            decoder.decode(&mut buf).unwrap(),
            Some(Request::UnknownPrefix {
                prefix: "z:".to_string(),
                input: "SELECT 1;".to_string(),
            })
        );
    }

    #[test]
    fn decoder_rejects_oversized_length_without_reserving() {
        let mut decoder = FrameDecoder;
        let mut buf = BytesMut::from(format!("${}\r\n", MAX_FRAME_LEN + 1).as_bytes());
        let cap_before = buf.capacity();
        let err = decoder.decode(&mut buf).unwrap_err();
        assert!(matches!(err, FrameError::FrameTooLarge));
        assert_eq!(buf.capacity(), cap_before);

        // Also test overflow digits
        let mut buf = BytesMut::from(&b"$999999999999999999999999999999\r\n"[..]);
        let err = decoder.decode(&mut buf).unwrap_err();
        assert!(matches!(err, FrameError::FrameTooLarge));
    }

    #[test]
    fn decoder_handles_auth_and_malformed_lines() {
        let mut decoder = FrameDecoder;
        let mut buf = BytesMut::from(&b"AUTH mypass\r\nGARBAGE\r\n$abc\r\n"[..]);
        assert_eq!(
            decoder.decode(&mut buf).unwrap(),
            Some(Request::Auth("mypass".to_string()))
        );
        assert_eq!(
            decoder.decode(&mut buf).unwrap(),
            Some(Request::Malformed("GARBAGE".to_string()))
        );
        assert_eq!(
            decoder.decode(&mut buf).unwrap(),
            Some(Request::Malformed("$abc".to_string()))
        );
    }

    #[tokio::test]
    async fn accept_loop_survives_induced_errors() {
        let (tx, rx) = watch::channel(false);
        let attempts = Arc::new(AtomicUsize::new(0));
        let accepted = Arc::new(AtomicUsize::new(0));

        let attempts_c = attempts.clone();
        let accepted_c = accepted.clone();
        let tx_c = tx.clone();

        run_accept_loop(
            move || {
                let n = attempts_c.fetch_add(1, Ordering::SeqCst);
                async move {
                    if n < 2 {
                        Err(io::Error::other("simulated EMFILE"))
                    } else {
                        Ok(n)
                    }
                }
            },
            rx,
            move |_item| {
                accepted_c.fetch_add(1, Ordering::SeqCst);
                let _ = tx_c.send(true);
            },
        )
        .await;

        assert_eq!(attempts.load(Ordering::SeqCst), 3);
        assert_eq!(accepted.load(Ordering::SeqCst), 1);
    }
}
