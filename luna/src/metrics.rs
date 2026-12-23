use duckdb::Connection;
use log::warn;
use std::{
    fmt::Write as _,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

const DEFAULT_MEMORY_CACHE_TTL: Duration = Duration::from_secs(2);

#[derive(Clone, Copy)]
enum GaugeField {
    ActiveConnections,
    ActiveQueries,
    QueuedQueries,
}

/// Shared lock-free server metrics and readiness state for TCP and HTTP listeners.
pub struct ServerMetrics {
    ready: AtomicBool,
    max_concurrent_queries: usize,
    active_connections: AtomicU64,
    active_queries: AtomicU64,
    queued_queries: AtomicU64,
    queries_ok: AtomicU64,
    queries_error: AtomicU64,
    queries_timeout: AtomicU64,
    queries_cancelled: AtomicU64,
    memory_conn: Option<Arc<Mutex<Connection>>>,
    memory_cache: Mutex<Option<(Instant, u64)>>,
    memory_ttl: Duration,
}

/// RAII guard that decrements its associated gauge on drop.
pub struct GaugeGuard {
    metrics: Arc<ServerMetrics>,
    field: GaugeField,
}

impl Drop for GaugeGuard {
    fn drop(&mut self) {
        self.metrics.gauge(self.field).fetch_sub(1, Ordering::Relaxed);
    }
}

impl ServerMetrics {
    pub fn new(max_concurrent_queries: usize, memory_conn: Option<Connection>) -> Self {
        Self {
            ready: AtomicBool::new(false),
            max_concurrent_queries: max_concurrent_queries.max(1),
            active_connections: AtomicU64::new(0),
            active_queries: AtomicU64::new(0),
            queued_queries: AtomicU64::new(0),
            queries_ok: AtomicU64::new(0),
            queries_error: AtomicU64::new(0),
            queries_timeout: AtomicU64::new(0),
            queries_cancelled: AtomicU64::new(0),
            memory_conn: memory_conn.map(|c| Arc::new(Mutex::new(c))),
            memory_cache: Mutex::new(None),
            memory_ttl: DEFAULT_MEMORY_CACHE_TTL,
        }
    }

    fn gauge(&self, field: GaugeField) -> &AtomicU64 {
        match field {
            GaugeField::ActiveConnections => &self.active_connections,
            GaugeField::ActiveQueries => &self.active_queries,
            GaugeField::QueuedQueries => &self.queued_queries,
        }
    }

    pub fn set_ready(&self, ready: bool) {
        self.ready.store(ready, Ordering::Release);
    }

    pub fn is_ready(&self) -> bool {
        self.ready.load(Ordering::Acquire)
    }

    pub fn in_flight_queries(&self) -> u64 {
        self.active_queries.load(Ordering::Relaxed) + self.queued_queries.load(Ordering::Relaxed)
    }

    pub fn track_connection(self: &Arc<Self>) -> GaugeGuard {
        self.active_connections.fetch_add(1, Ordering::Relaxed);
        GaugeGuard {
            metrics: self.clone(),
            field: GaugeField::ActiveConnections,
        }
    }

    pub fn track_queued_query(self: &Arc<Self>) -> GaugeGuard {
        self.queued_queries.fetch_add(1, Ordering::Relaxed);
        GaugeGuard {
            metrics: self.clone(),
            field: GaugeField::QueuedQueries,
        }
    }

    pub fn track_active_query(self: &Arc<Self>) -> GaugeGuard {
        self.active_queries.fetch_add(1, Ordering::Relaxed);
        GaugeGuard {
            metrics: self.clone(),
            field: GaugeField::ActiveQueries,
        }
    }

    pub fn record_query_ok(&self) {
        self.queries_ok.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_query_error(&self) {
        self.queries_error.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_query_timeout(&self) {
        self.queries_timeout.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_query_cancelled(&self) {
        self.queries_cancelled.fetch_add(1, Ordering::Relaxed);
    }

    /// Returns a TTL-cached snapshot of DuckDB memory usage without consuming a
    /// client query concurrency permit.
    pub async fn duckdb_memory_bytes(self: &Arc<Self>) -> u64 {
        if let Some((captured_at, bytes)) = *self.memory_cache.lock().unwrap_or_else(|e| e.into_inner())
            && captured_at.elapsed() < self.memory_ttl
        {
            return bytes;
        }

        let Some(conn_arc) = self.memory_conn.clone() else {
            return 0;
        };

        let result = tokio::task::spawn_blocking(move || {
            let conn = conn_arc.lock().unwrap_or_else(|e| e.into_inner());
            // Cast SUM(memory_usage_bytes) to BIGINT because DuckDB returns HUGEINT.
            conn.query_row(
                "SELECT CAST(COALESCE(SUM(memory_usage_bytes), 0) AS BIGINT) FROM duckdb_memory();",
                [],
                |row| row.get::<_, i64>(0),
            )
        })
        .await;

        let bytes = match result {
            Ok(Ok(val)) => u64::try_from(val).unwrap_or(0),
            Ok(Err(e)) => {
                warn!("failed to query duckdb_memory(): {}", e);
                return self
                    .memory_cache
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .map(|(_, b)| b)
                    .unwrap_or(0);
            }
            Err(e) => {
                warn!("duckdb_memory() task failed: {}", e);
                return self
                    .memory_cache
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .map(|(_, b)| b)
                    .unwrap_or(0);
            }
        };

        *self.memory_cache.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), bytes));
        bytes
    }

    pub fn render_prometheus(&self, duckdb_memory_bytes: u64) -> String {
        let mut out = String::with_capacity(768);
        let _ = writeln!(
            out,
            "# HELP luna_active_connections Current number of open TCP client connections."
        );
        let _ = writeln!(out, "# TYPE luna_active_connections gauge");
        let _ = writeln!(
            out,
            "luna_active_connections {}",
            self.active_connections.load(Ordering::Relaxed)
        );

        let _ = writeln!(
            out,
            "# HELP luna_active_queries Current number of statements executing against DuckDB."
        );
        let _ = writeln!(out, "# TYPE luna_active_queries gauge");
        let _ = writeln!(
            out,
            "luna_active_queries {}",
            self.active_queries.load(Ordering::Relaxed)
        );

        let _ = writeln!(
            out,
            "# HELP luna_queued_queries Current number of statements waiting for a concurrency slot."
        );
        let _ = writeln!(out, "# TYPE luna_queued_queries gauge");
        let _ = writeln!(
            out,
            "luna_queued_queries {}",
            self.queued_queries.load(Ordering::Relaxed)
        );

        let _ = writeln!(
            out,
            "# HELP luna_max_concurrent_queries Configured maximum concurrent DuckDB statements."
        );
        let _ = writeln!(out, "# TYPE luna_max_concurrent_queries gauge");
        let _ = writeln!(out, "luna_max_concurrent_queries {}", self.max_concurrent_queries);

        let _ = writeln!(
            out,
            "# HELP luna_queries_total Total number of completed statements by outcome status."
        );
        let _ = writeln!(out, "# TYPE luna_queries_total counter");
        let _ = writeln!(
            out,
            "luna_queries_total{{status=\"ok\"}} {}",
            self.queries_ok.load(Ordering::Relaxed)
        );
        let _ = writeln!(
            out,
            "luna_queries_total{{status=\"error\"}} {}",
            self.queries_error.load(Ordering::Relaxed)
        );
        let _ = writeln!(
            out,
            "luna_queries_total{{status=\"timeout\"}} {}",
            self.queries_timeout.load(Ordering::Relaxed)
        );
        let _ = writeln!(
            out,
            "luna_queries_total{{status=\"cancelled\"}} {}",
            self.queries_cancelled.load(Ordering::Relaxed)
        );

        let _ = writeln!(
            out,
            "# HELP luna_duckdb_memory_bytes Reported DuckDB memory usage in bytes."
        );
        let _ = writeln!(out, "# TYPE luna_duckdb_memory_bytes gauge");
        let _ = writeln!(out, "luna_duckdb_memory_bytes {duckdb_memory_bytes}");
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gauge_guards_increment_and_decrement() {
        let metrics = Arc::new(ServerMetrics::new(4, None));
        let conn_guard = metrics.track_connection();
        let queued_guard = metrics.track_queued_query();
        let active_guard = metrics.track_active_query();

        assert_eq!(metrics.active_connections.load(Ordering::Relaxed), 1);
        assert_eq!(metrics.queued_queries.load(Ordering::Relaxed), 1);
        assert_eq!(metrics.active_queries.load(Ordering::Relaxed), 1);
        assert_eq!(metrics.in_flight_queries(), 2);

        drop(queued_guard);
        assert_eq!(metrics.queued_queries.load(Ordering::Relaxed), 0);
        assert_eq!(metrics.in_flight_queries(), 1);

        drop(active_guard);
        drop(conn_guard);
        assert_eq!(metrics.active_connections.load(Ordering::Relaxed), 0);
        assert_eq!(metrics.active_queries.load(Ordering::Relaxed), 0);
        assert_eq!(metrics.in_flight_queries(), 0);
    }

    #[test]
    fn render_prometheus_formats_all_required_metrics() {
        let metrics = ServerMetrics::new(6, None);
        metrics.record_query_ok();
        metrics.record_query_ok();
        metrics.record_query_error();
        metrics.record_query_timeout();
        metrics.record_query_cancelled();

        let text = metrics.render_prometheus(12345);
        for line in [
            "luna_active_connections 0",
            "luna_active_queries 0",
            "luna_queued_queries 0",
            "luna_max_concurrent_queries 6",
            "luna_queries_total{status=\"ok\"} 2",
            "luna_queries_total{status=\"error\"} 1",
            "luna_queries_total{status=\"timeout\"} 1",
            "luna_queries_total{status=\"cancelled\"} 1",
            "luna_duckdb_memory_bytes 12345",
        ] {
            assert!(text.contains(line), "missing {line:?} in:\n{text}");
        }
    }

    #[tokio::test]
    async fn duckdb_memory_bytes_queries_in_memory_connection() {
        let conn = Connection::open_in_memory().expect("open in-memory db");
        let metrics = Arc::new(ServerMetrics::new(2, Some(conn)));
        let bytes = metrics.duckdb_memory_bytes().await;
        // Smoke-check that the query succeeds and caches cleanly without error.
        let cached = metrics.duckdb_memory_bytes().await;
        assert_eq!(bytes, cached);
    }
}
