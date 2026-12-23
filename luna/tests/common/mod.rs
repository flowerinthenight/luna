use anyhow::{Result, anyhow, bail};
use duckdb::{
    Connection,
    arrow::{
        array::{Array, StringArray},
        ipc::reader::StreamReader,
        record_batch::RecordBatch,
    },
    params,
};
use std::{
    collections::HashSet,
    io::{Cursor, Read},
    net::TcpListener,
    process::{Child, Command, Stdio},
    sync::{Mutex, OnceLock},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpStream,
    sync::OnceCell,
    time::timeout,
};

pub const MAX_FRAME_LEN: usize = 16 * 1024 * 1024;

static DB_HOME_DIR: OnceCell<String> = OnceCell::const_new();
static USED_PORTS: OnceLock<Mutex<HashSet<u16>>> = OnceLock::new();

/// Pre-installs the DuckDB `httpfs` extension once into a test-scoped home
/// directory so parallel `luna` test processes do not race on `INSTALL httpfs;`.
pub async fn db_home_dir() -> Result<&'static str> {
    let dir = DB_HOME_DIR
        .get_or_try_init(|| async {
            let path = std::env::temp_dir().join(format!("luna-test-home-{}", std::process::id()));
            std::fs::create_dir_all(&path)?;
            let dir_str = path.to_string_lossy().into_owned();
            let dir_clone = dir_str.clone();
            tokio::task::spawn_blocking(move || -> Result<()> {
                let conn = Connection::open_in_memory()?;
                conn.execute(&format!("SET home_directory = '{dir_clone}';"), params![])?;
                conn.execute("INSTALL httpfs;", params![])?;
                conn.execute("LOAD httpfs;", params![])?;
                Ok(())
            })
            .await??;
            Ok::<String, anyhow::Error>(dir_str)
        })
        .await?;
    Ok(dir.as_str())
}

pub fn allocate_port() -> Result<u16> {
    let mut used = USED_PORTS.get_or_init(|| Mutex::new(HashSet::new())).lock().unwrap();
    for _ in 0..100 {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        if used.insert(port) {
            return Ok(port);
        }
    }
    bail!("failed to allocate unique test port");
}

pub struct TestServer {
    pub addr: String,
    pub child: Child,
}

impl TestServer {
    pub async fn spawn(extra_args: &[&str]) -> Result<Self> {
        let home_dir = db_home_dir().await?;
        let port = allocate_port()?;

        let addr = format!("127.0.0.1:{port}");
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_luna"));
        cmd.arg("--api-host-port")
            .arg(&addr)
            .arg("--db-home-dir")
            .arg(home_dir)
            .args(extra_args)
            .env("RUST_LOG", "info")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = cmd.spawn()?;

        for _ in 0..100 {
            if let Some(status) = child.try_wait()? {
                let mut stderr = String::new();
                if let Some(mut pipe) = child.stderr.take() {
                    let _ = pipe.read_to_string(&mut stderr);
                }
                bail!("luna exited early with status {status}; stderr:\n{stderr}");
            }
            if TcpStream::connect(&addr).await.is_ok() {
                return Ok(Self { addr, child });
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        let _ = child.kill();
        let _ = child.wait();
        bail!("timed out waiting for luna on {addr}");
    }

    pub async fn connect(&self) -> Result<TestClient> {
        let stream = TcpStream::connect(&self.addr).await?;
        stream.set_nodelay(true)?;
        Ok(TestClient { stream })
    }

    pub fn stop_and_read_stderr(mut self) -> String {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let mut stderr = String::new();
        if let Some(mut pipe) = self.child.stderr.take() {
            let _ = pipe.read_to_string(&mut stderr);
        }
        stderr
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub struct TestClient<S = TcpStream> {
    pub stream: S,
}

impl TestClient<TcpStream> {
    pub fn encode_frame(payload: &str) -> Vec<u8> {
        format!("${}\r\n{}\r\n", payload.len(), payload).into_bytes()
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> TestClient<S> {
    pub async fn send_raw(&mut self, data: &[u8]) -> Result<()> {
        self.stream.write_all(data).await?;
        self.stream.flush().await?;
        Ok(())
    }

    pub async fn send_frame(&mut self, payload: &str) -> Result<()> {
        let frame = TestClient::encode_frame(payload);
        self.send_raw(&frame).await
    }

    pub async fn send_auth(&mut self, password: &str) -> Result<()> {
        self.send_raw(format!("AUTH {password}\r\n").as_bytes()).await
    }

    /// Reads exactly one Arrow IPC stream message sequence (ending with the
    /// 0xFFFFFFFF 0x00000000 EOS marker) and decodes it into record batches.
    pub async fn read_ipc_stream(&mut self) -> Result<Vec<RecordBatch>> {
        let raw = timeout(Duration::from_secs(10), read_one_ipc_stream_bytes(&mut self.stream))
            .await
            .map_err(|_| anyhow!("timed out reading Arrow IPC stream"))??;

        let reader = StreamReader::try_new(Cursor::new(raw), None)?;
        let mut batches = Vec::new();
        for batch in reader {
            batches.push(batch?);
        }
        Ok(batches)
    }

    pub async fn exec(&mut self, sql: &str) -> Result<(String, String)> {
        self.send_frame(&format!("x:{sql}")).await?;
        let batches = self.read_ipc_stream().await?;
        extract_status(&batches)
    }

    pub async fn query(&mut self, sql: &str) -> Result<Vec<RecordBatch>> {
        self.send_frame(&format!("q:{sql}")).await?;
        self.read_ipc_stream().await
    }
}

pub async fn read_one_ipc_stream_bytes<R: AsyncReadExt + Unpin>(reader: &mut R) -> Result<Vec<u8>> {
    let mut raw = Vec::new();
    loop {
        let mut hdr = [0u8; 8];
        reader.read_exact(&mut hdr).await?;
        raw.extend_from_slice(&hdr);

        let cont = u32::from_le_bytes(hdr[0..4].try_into()?);
        if cont != 0xFFFF_FFFF {
            bail!("invalid Arrow IPC continuation marker: {cont:#x}");
        }

        let meta_len = u32::from_le_bytes(hdr[4..8].try_into()?) as usize;
        if meta_len == 0 {
            break;
        }

        let mut meta = vec![0u8; meta_len];
        reader.read_exact(&mut meta).await?;
        raw.extend_from_slice(&meta);

        let body_len = flatbuffer_message_body_length(&meta)?;
        if body_len > 0 {
            let mut body = vec![0u8; body_len];
            reader.read_exact(&mut body).await?;
            raw.extend_from_slice(&body);
        }
    }
    Ok(raw)
}

fn flatbuffer_message_body_length(meta: &[u8]) -> Result<usize> {
    if meta.len() < 8 {
        bail!("Arrow IPC metadata too short: {}", meta.len());
    }
    let root_off = u32::from_le_bytes(meta[0..4].try_into()?) as usize;
    if root_off + 4 > meta.len() {
        bail!("invalid FlatBuffer root offset");
    }
    let vtable_rel = i32::from_le_bytes(meta[root_off..root_off + 4].try_into()?) as isize;
    let vtable_off = (root_off as isize - vtable_rel) as usize;
    if vtable_off + 4 > meta.len() {
        bail!("invalid FlatBuffer vtable offset");
    }
    let vtable_len = u16::from_le_bytes(meta[vtable_off..vtable_off + 2].try_into()?) as usize;
    // Arrow Message.fbs field index 3 is bodyLength: long (offset 4 + 3*2 = 10).
    if vtable_len < 12 {
        return Ok(0);
    }
    let field_off = u16::from_le_bytes(meta[vtable_off + 10..vtable_off + 12].try_into()?) as usize;
    if field_off == 0 {
        return Ok(0);
    }
    let val_off = root_off + field_off;
    if val_off + 8 > meta.len() {
        bail!("invalid bodyLength field offset");
    }
    let body_len = i64::from_le_bytes(meta[val_off..val_off + 8].try_into()?);
    if body_len < 0 {
        bail!("negative Arrow IPC bodyLength: {body_len}");
    }
    Ok(body_len as usize)
}

pub fn extract_status(batches: &[RecordBatch]) -> Result<(String, String)> {
    if batches.len() != 1 {
        bail!("expected 1 status batch, got {}", batches.len());
    }
    let batch = &batches[0];
    let schema = batch.schema();
    if schema.fields().len() != 2 || schema.field(0).name() != "input" || schema.field(1).name() != "error" {
        bail!("unexpected status schema: {schema:?}");
    }
    if batch.num_rows() != 1 {
        bail!("expected 1 row in status batch, got {}", batch.num_rows());
    }
    let input_col = batch
        .column(0)
        .as_any()
        .downcast_ref::<StringArray>()
        .ok_or_else(|| anyhow!("input column is not Utf8"))?;
    let error_col = batch
        .column(1)
        .as_any()
        .downcast_ref::<StringArray>()
        .ok_or_else(|| anyhow!("error column is not Utf8"))?;

    Ok((input_col.value(0).to_string(), error_col.value(0).to_string()))
}
