use clap::Parser;

fn parse_positive_usize(s: &str) -> Result<usize, String> {
    let val: usize = s.parse().map_err(|e| format!("{e}"))?;
    if val == 0 {
        return Err("must be at least 1".to_string());
    }
    Ok(val)
}

#[derive(Parser, Debug)]
#[command(version, about, long_about = None)]
pub struct Args {
    /// API (TCP) host:port (format should be host:port)
    #[arg(long, default_value = "0.0.0.0:7688")]
    pub api_host_port: String,

    /// Optional HTTP health, readiness, and Prometheus metrics host:port (disabled when "?")
    #[arg(long, default_value = "?")]
    pub health_host_port: String,

    /// DB home directory
    #[arg(long, default_value = "/tmp")]
    pub db_home_dir: String,

    /// Node ID (format should be host:port)
    #[arg(long, default_value = "0.0.0.0:8080")]
    pub node_id: String,

    /// Optional, Spanner database (for hedge-rs)
    /// Format: "projects/{p}/instances/{i}/databases/{db}"
    #[arg(long, default_value = "?", verbatim_doc_comment)]
    pub hedge_db: String,

    /// Optional, Spanner lock table (for hedge-rs)
    #[arg(long, default_value = "luna")]
    pub hedge_table: String,

    /// Optional, lock name (for hedge-rs)
    #[arg(long, default_value = "luna")]
    pub hedge_lockname: String,

    /// Password, requires AUTH when set (other than "?")
    #[arg(long, default_value = "?")]
    pub passwd: String,

    /// Optional path to TLS server certificate chain PEM file
    #[arg(long)]
    pub tls_cert: Option<String>,

    /// Optional path to TLS server private key PEM file
    #[arg(long)]
    pub tls_key: Option<String>,

    /// Optional path to client CA bundle PEM file for mutual TLS (requires --tls-cert and --tls-key)
    #[arg(long)]
    pub tls_client_ca: Option<String>,

    /// Maximum number of queries executing against DuckDB concurrently
    #[arg(long, default_value_t = num_cpus::get(), value_parser = parse_positive_usize)]
    pub max_concurrent_queries: usize,

    /// Optional per-statement execution timeout in seconds
    #[arg(long, value_parser = parse_positive_usize)]
    pub query_timeout: Option<usize>,

    /// Optional DuckDB memory limit (e.g., 64GB, 512MiB, or 80%)
    #[arg(long)]
    pub memory_limit: Option<String>,

    /// Optional directory for DuckDB out-of-core disk spilling
    #[arg(long)]
    pub temp_directory: Option<String>,

    /// Optional cap on DuckDB disk spill usage (e.g., 200GB or 10GiB)
    #[arg(long)]
    pub max_temp_directory_size: Option<String>,

    /// Optional DuckDB internal worker thread count (independent of --max-concurrent-queries)
    #[arg(long, value_parser = parse_positive_usize)]
    pub duckdb_threads: Option<usize>,

    /// Comma-separated DuckDB extensions to load at startup
    #[arg(long, default_value = "httpfs")]
    pub extensions: String,

    /// Optional local directory containing DuckDB extensions
    #[arg(long)]
    pub extension_directory: Option<String>,

    /// Disable automatic extension installation and only LOAD local extensions
    #[arg(long, default_value_t = false)]
    pub offline_extensions: bool,

    /// Optional path to a SQL file executed at startup before accepting clients
    #[arg(long)]
    pub init_sql: Option<String>,

    /// Create a default S3 secret using DuckDB's AWS credential_chain provider
    #[arg(long, default_value_t = false)]
    pub s3_credential_chain: bool,

    /// Optional AWS region for --s3-credential-chain
    #[arg(long)]
    pub s3_region: Option<String>,

    /// Test anything, set to any value (other than "?") to enable
    #[arg(long, default_value = "?")]
    pub scratch: String,
}
