use crate::metrics::ServerMetrics;
use anyhow::{Result, anyhow};
use log::*;
use memchr::memmem;
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::watch,
    time::timeout,
};

const MAX_HTTP_HEADER_BYTES: usize = 8 * 1024;
const HTTP_READ_TIMEOUT: Duration = Duration::from_secs(5);
const HEADER_END: &[u8] = b"\r\n\r\n";

pub struct HealthServer {
    listener: TcpListener,
    metrics: Arc<ServerMetrics>,
}

impl HealthServer {
    pub async fn bind(host_port: &str, metrics: Arc<ServerMetrics>) -> Result<Self> {
        let listener = TcpListener::bind(host_port)
            .await
            .map_err(|e| anyhow!("failed to bind health endpoint {host_port}: {e}"))?;
        info!("health server listening from {}", listener.local_addr()?);
        Ok(Self { listener, metrics })
    }

    pub async fn run(self, mut shutdown: watch::Receiver<bool>) {
        let mut backoff_ms: u64 = 0;

        loop {
            if *shutdown.borrow() {
                info!("health server shutting down");
                break;
            }
            tokio::select! {
                biased;
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        info!("health server shutting down");
                        break;
                    }
                }
                res = self.listener.accept() => {
                    match res {
                        Ok((stream, _addr)) => {
                            backoff_ms = 0;
                            let metrics = self.metrics.clone();
                            tokio::spawn(async move {
                                if let Err(e) = handle_http_conn(stream, metrics).await {
                                    debug!("health connection error: {}", e);
                                }
                            });
                        }
                        Err(e) => {
                            error!("health server accept failed: {}", e);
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
}

fn parse_request_line(line: &str) -> Option<(&str, &str)> {
    let mut parts = line.split_ascii_whitespace();
    let method = parts.next()?;
    let target = parts.next()?;
    let version = parts.next()?;
    if parts.next().is_some() || !version.starts_with("HTTP/") {
        return None;
    }
    let path = target.split('?').next().unwrap_or(target);
    Some((method, path))
}

async fn write_response(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    extra_headers: &str,
    body: &str,
) -> std::io::Result<()> {
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n{extra_headers}Connection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(header.as_bytes()).await?;
    stream.write_all(body.as_bytes()).await?;
    stream.shutdown().await
}

async fn handle_http_conn(mut stream: TcpStream, metrics: Arc<ServerMetrics>) -> std::io::Result<()> {
    let mut buf = Vec::with_capacity(512);
    let mut chunk = [0u8; 1024];

    let header_ok = timeout(HTTP_READ_TIMEOUT, async {
        loop {
            let n = stream.read(&mut chunk).await?;
            if n == 0 {
                return Ok::<bool, std::io::Error>(false);
            }
            if buf.len() + n > MAX_HTTP_HEADER_BYTES {
                return Ok(false);
            }
            buf.extend_from_slice(&chunk[..n]);
            if memmem::find(&buf, HEADER_END).is_some() || memmem::find(&buf, b"\n\n").is_some() {
                return Ok(true);
            }
        }
    })
    .await;

    match header_ok {
        Ok(Ok(true)) => {}
        Ok(Ok(false)) => {
            if !buf.is_empty() {
                let _ = write_response(
                    &mut stream,
                    "400 Bad Request",
                    "text/plain; charset=utf-8",
                    "",
                    "bad request\n",
                )
                .await;
            }
            return Ok(());
        }
        Ok(Err(e)) => return Err(e),
        Err(_) => return Ok(()),
    }

    let first_line = buf
        .split(|&b| b == b'\n')
        .next()
        .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
        .and_then(|line| std::str::from_utf8(line).ok());

    let Some((method, path)) = first_line.and_then(parse_request_line) else {
        return write_response(
            &mut stream,
            "400 Bad Request",
            "text/plain; charset=utf-8",
            "",
            "bad request\n",
        )
        .await;
    };

    match path {
        "/healthz" | "/readyz" | "/metrics" if method != "GET" => {
            write_response(
                &mut stream,
                "405 Method Not Allowed",
                "text/plain; charset=utf-8",
                "Allow: GET\r\n",
                "method not allowed\n",
            )
            .await
        }
        "/healthz" => write_response(&mut stream, "200 OK", "text/plain; charset=utf-8", "", "ok\n").await,
        "/readyz" => {
            if metrics.is_ready() {
                write_response(&mut stream, "200 OK", "text/plain; charset=utf-8", "", "ready\n").await
            } else {
                write_response(
                    &mut stream,
                    "503 Service Unavailable",
                    "text/plain; charset=utf-8",
                    "",
                    "not ready\n",
                )
                .await
            }
        }
        "/metrics" => {
            let mem_bytes = metrics.duckdb_memory_bytes().await;
            let body = metrics.render_prometheus(mem_bytes);
            write_response(&mut stream, "200 OK", "text/plain; version=0.0.4", "", &body).await
        }
        _ => {
            write_response(
                &mut stream,
                "404 Not Found",
                "text/plain; charset=utf-8",
                "",
                "not found\n",
            )
            .await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_request_line_handles_paths_queries_and_invalid_input() {
        assert_eq!(parse_request_line("GET /healthz HTTP/1.1"), Some(("GET", "/healthz")));
        assert_eq!(
            parse_request_line("GET /metrics?foo=bar HTTP/1.0"),
            Some(("GET", "/metrics"))
        );
        assert_eq!(parse_request_line("POST /readyz HTTP/1.1"), Some(("POST", "/readyz")));
        assert_eq!(parse_request_line("GET /healthz"), None);
        assert_eq!(parse_request_line("GET /healthz FTP/1.0"), None);
        assert_eq!(parse_request_line("GET /healthz HTTP/1.1 extra"), None);
        assert_eq!(parse_request_line(""), None);
    }
}
