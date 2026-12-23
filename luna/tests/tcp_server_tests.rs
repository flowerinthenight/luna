mod common;

use common::{MAX_FRAME_LEN, TestClient, TestServer, extract_status};
use duckdb::arrow::array::{Array, Int32Array, Int64Array, StringArray};
use std::time::Duration;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    time::timeout,
};

#[tokio::test]
async fn smoke_start_and_stop() {
    let server = TestServer::spawn(&[]).await.expect("spawn server");
    let _client = server.connect().await.expect("connect");
}

#[tokio::test]
async fn characterization_basic_requests() {
    let server = TestServer::spawn(&[]).await.expect("spawn server");
    let mut client = server.connect().await.expect("connect");

    // 1. Single x: execute returns OK
    let (input, status) = client
        .exec("CREATE TABLE t1 (id INTEGER, name VARCHAR);")
        .await
        .expect("create table");
    assert_eq!(input, "CREATE TABLE t1 (id INTEGER, name VARCHAR);");
    assert_eq!(status, "OK");

    // 2. Empty query result returns EMPTY
    let batches = client.query("SELECT * FROM t1;").await.expect("empty query");
    let (_, status) = extract_status(&batches).expect("empty status");
    assert_eq!(status, "EMPTY");

    // 3. Insert and query rows
    let (_, status) = client
        .exec("INSERT INTO t1 VALUES (1, 'alice'), (2, 'bob');")
        .await
        .expect("insert");
    assert_eq!(status, "OK");

    let batches = client.query("SELECT id FROM t1 ORDER BY id;").await.expect("select");
    assert_eq!(batches.len(), 1);
    let ids = batches[0]
        .column(0)
        .as_any()
        .downcast_ref::<Int32Array>()
        .expect("Int32Array");
    assert_eq!(ids.len(), 2);
    assert_eq!(ids.value(0), 1);
    assert_eq!(ids.value(1), 2);

    // 4. Invalid SQL returns database error and keeps connection open
    let batches = client
        .query("SELECT * FROM does_not_exist;")
        .await
        .expect("invalid sql");
    let (input, err) = extract_status(&batches).expect("error status");
    assert_eq!(input, "SELECT * FROM does_not_exist;");
    assert!(err.contains("does_not_exist"), "unexpected error: {err}");

    // 5. Unknown prefix returns error and keeps connection open
    client.send_frame("z:SELECT 1;").await.expect("send unknown prefix");
    let batches = client.read_ipc_stream().await.expect("unknown prefix resp");
    let (_, err) = extract_status(&batches).expect("unknown prefix status");
    assert!(err.contains("z:"), "expected prefix in error, got: {err}");

    // 6. Malformed frame returns error and keeps connection open
    client.send_raw(b"NOT_A_FRAME\r\n").await.expect("send malformed");
    let batches = client.read_ipc_stream().await.expect("malformed resp");
    let (_, err) = extract_status(&batches).expect("malformed status");
    assert!(
        err.to_uppercase().contains("INVALID"),
        "expected INVALID in error, got: {err}"
    );

    // 7. Connection is still usable after all errors above
    let batches = client.query("SELECT 42 AS answer;").await.expect("still alive");
    let col = batches[0]
        .column(0)
        .as_any()
        .downcast_ref::<Int32Array>()
        .expect("Int32Array");
    assert_eq!(col.value(0), 42);
}

#[tokio::test]
async fn auth_per_connection() {
    let server = TestServer::spawn(&["--passwd", "secret123"])
        .await
        .expect("spawn with passwd");

    // Wrong password returns DENIED and closes connection
    let mut bad = server.connect().await.expect("connect bad");
    bad.send_auth("wrong").await.expect("send wrong auth");
    let batches = bad.read_ipc_stream().await.expect("read denied");
    let (_, err) = extract_status(&batches).expect("denied status");
    assert_eq!(err, "DENIED");

    let mut eof_buf = [0u8; 16];
    let n = timeout(Duration::from_secs(2), bad.stream.read(&mut eof_buf))
        .await
        .expect("read eof timeout")
        .expect("read eof");
    assert_eq!(n, 0, "expected connection closed after DENIED");

    // Non-AUTH first frame returns DENIED and closes connection
    let mut unauth = server.connect().await.expect("connect unauth");
    unauth.send_frame("q:SELECT 1;").await.expect("send unauth query");
    let batches = unauth.read_ipc_stream().await.expect("read denied 2");
    let (_, err) = extract_status(&batches).expect("denied status 2");
    assert_eq!(err, "DENIED");

    // Correct AUTH unlocks connection
    let mut good = server.connect().await.expect("connect good");
    good.send_auth("secret123").await.expect("send good auth");
    let batches = good.read_ipc_stream().await.expect("read ok");
    let (_, status) = extract_status(&batches).expect("auth ok status");
    assert_eq!(status, "OK");

    let batches = good.query("SELECT 7;").await.expect("query after auth");
    let col = batches[0]
        .column(0)
        .as_any()
        .downcast_ref::<Int32Array>()
        .expect("Int32Array");
    assert_eq!(col.value(0), 7);

    // Second connection must authenticate independently
    let mut second = server.connect().await.expect("connect second");
    second.send_frame("q:SELECT 7;").await.expect("send second unauth");
    let batches = second.read_ipc_stream().await.expect("read second denied");
    let (_, err) = extract_status(&batches).expect("second denied");
    assert_eq!(err, "DENIED");
}

#[tokio::test]
async fn complete_consumption_two_frames_in_one_write() {
    let server = TestServer::spawn(&[]).await.expect("spawn server");
    let mut client = server.connect().await.expect("connect");

    let mut both = TestClient::encode_frame("q:SELECT 10;");
    both.extend_from_slice(&TestClient::encode_frame("q:SELECT 20;"));
    client.send_raw(&both).await.expect("write two frames");

    let b1 = client.read_ipc_stream().await.expect("first response");
    let b2 = client.read_ipc_stream().await.expect("second response");

    let c1 = b1[0]
        .column(0)
        .as_any()
        .downcast_ref::<Int32Array>()
        .expect("Int32Array");
    let c2 = b2[0]
        .column(0)
        .as_any()
        .downcast_ref::<Int32Array>()
        .expect("Int32Array");
    assert_eq!(c1.value(0), 10);
    assert_eq!(c2.value(0), 20);
}

#[tokio::test]
async fn bounded_frame_length_rejects_oversized_header() {
    // 1. Before auth when --passwd is set: connection closes without sending DENIED
    let server = TestServer::spawn(&["--passwd", "secret123"])
        .await
        .expect("spawn server");
    let mut client = server.connect().await.expect("connect");

    let oversized = MAX_FRAME_LEN + 1;
    client
        .send_raw(format!("${oversized}\r\n").as_bytes())
        .await
        .expect("send oversized header");

    let mut received = Vec::new();
    let closed = timeout(Duration::from_secs(3), client.stream.read_to_end(&mut received)).await;
    assert!(
        matches!(closed, Ok(Ok(_))),
        "expected server to close connection on oversized frame header"
    );
    assert!(
        received.is_empty(),
        "expected immediate close without auth response, got {} bytes",
        received.len()
    );

    // Server remains healthy for normal connections
    let mut good = server.connect().await.expect("connect good");
    good.send_auth("secret123").await.expect("auth");
    let batches = good.read_ipc_stream().await.expect("auth ok");
    let (_, status) = extract_status(&batches).expect("status");
    assert_eq!(status, "OK");

    // 2. Without --passwd: oversized header also rejected immediately
    let open_server = TestServer::spawn(&[]).await.expect("spawn open server");
    let mut c = open_server.connect().await.expect("connect open");
    c.send_raw(format!("${oversized}\r\n").as_bytes())
        .await
        .expect("send oversized header");
    let mut open_received = Vec::new();
    let closed = timeout(Duration::from_secs(3), c.stream.read_to_end(&mut open_received)).await;
    assert!(matches!(closed, Ok(Ok(_))));
    assert!(open_received.is_empty());
}

#[tokio::test]
async fn per_connection_sessions_transactions_and_temp_tables() {
    let server = TestServer::spawn(&[]).await.expect("spawn server");
    let mut c1 = server.connect().await.expect("connect c1");
    let mut c2 = server.connect().await.expect("connect c2");

    // Persistent table setup
    let (_, status) = c1.exec("CREATE TABLE items (v INTEGER);").await.unwrap();
    assert_eq!(status, "OK");

    // Transaction commit
    assert_eq!(c1.exec("BEGIN TRANSACTION;").await.unwrap().1, "OK");
    assert_eq!(c1.exec("INSERT INTO items VALUES (100);").await.unwrap().1, "OK");
    assert_eq!(c1.exec("COMMIT;").await.unwrap().1, "OK");

    let b = c2.query("SELECT COUNT(*) FROM items;").await.unwrap();
    let cnt = b[0].column(0).as_any().downcast_ref::<Int64Array>().unwrap();
    assert_eq!(cnt.value(0), 1);

    // Transaction rollback
    assert_eq!(c1.exec("BEGIN TRANSACTION;").await.unwrap().1, "OK");
    assert_eq!(c1.exec("INSERT INTO items VALUES (200);").await.unwrap().1, "OK");
    assert_eq!(c1.exec("ROLLBACK;").await.unwrap().1, "OK");

    let b = c2.query("SELECT COUNT(*) FROM items;").await.unwrap();
    let cnt = b[0].column(0).as_any().downcast_ref::<Int64Array>().unwrap();
    assert_eq!(cnt.value(0), 1);

    // Temp table visible on c1, not visible on c2
    assert_eq!(c1.exec("CREATE TEMP TABLE my_tmp (x INTEGER);").await.unwrap().1, "OK");
    assert_eq!(c1.exec("INSERT INTO my_tmp VALUES (77);").await.unwrap().1, "OK");

    let b = c1.query("SELECT x FROM my_tmp;").await.unwrap();
    let col = b[0].column(0).as_any().downcast_ref::<Int32Array>().unwrap();
    assert_eq!(col.value(0), 77);

    let b2 = c2.query("SELECT x FROM my_tmp;").await.unwrap();
    let (_, err) = extract_status(&b2).unwrap();
    assert!(
        err.contains("my_tmp"),
        "expected missing temp table error on c2, got: {err}"
    );
}

#[tokio::test]
async fn response_ordering_slow_then_fast() {
    let server = TestServer::spawn(&[]).await.expect("spawn server");
    let mut client = server.connect().await.expect("connect");

    let slow = "q:SELECT COUNT(*) AS n FROM range(5000000);";
    let fast = "q:SELECT 999 AS n;";
    let mut payload = TestClient::encode_frame(slow);
    payload.extend_from_slice(&TestClient::encode_frame(fast));
    client.send_raw(&payload).await.expect("send slow+fast");

    let b1 = client.read_ipc_stream().await.expect("slow response");
    let b2 = client.read_ipc_stream().await.expect("fast response");

    let c1 = b1[0].column(0).as_any().downcast_ref::<Int64Array>().unwrap();
    let c2 = b2[0].column(0).as_any().downcast_ref::<Int32Array>().unwrap();
    assert_eq!(c1.value(0), 5_000_000);
    assert_eq!(c2.value(0), 999);
}

#[tokio::test]
async fn split_frame_across_segments_and_embedded_crlf() {
    let server = TestServer::spawn(&[]).await.expect("spawn server");
    let mut client = server.connect().await.expect("connect");

    let frame = TestClient::encode_frame("q:SELECT\r\n123\r\nAS v;");
    let mid = frame.len() / 2;
    client.stream.write_all(&frame[..mid]).await.unwrap();
    client.stream.flush().await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    client.stream.write_all(&frame[mid..]).await.unwrap();
    client.stream.flush().await.unwrap();

    let b = client.read_ipc_stream().await.expect("split frame response");
    let c = b[0].column(0).as_any().downcast_ref::<Int32Array>().unwrap();
    assert_eq!(c.value(0), 123);
}

#[tokio::test]
async fn abandoned_transaction_rolls_back_and_concurrent_sessions_isolated() {
    let server = TestServer::spawn(&[]).await.expect("spawn server");
    let mut c1 = server.connect().await.expect("connect c1");
    let mut c2 = server.connect().await.expect("connect c2");

    assert_eq!(c1.exec("CREATE TABLE tx_iso (v INTEGER);").await.unwrap().1, "OK");

    // Start transaction on c1, insert a row, verify c2 does not see it, then drop c1.
    assert_eq!(c1.exec("BEGIN TRANSACTION;").await.unwrap().1, "OK");
    assert_eq!(c1.exec("INSERT INTO tx_iso VALUES (1);").await.unwrap().1, "OK");

    let b = c2.query("SELECT COUNT(*) FROM tx_iso;").await.unwrap();
    let cnt = b[0].column(0).as_any().downcast_ref::<Int64Array>().unwrap();
    assert_eq!(cnt.value(0), 0, "c2 must not see uncommitted row from c1");

    // Abandon c1 without committing
    drop(c1);
    tokio::time::sleep(Duration::from_millis(100)).await;

    let b = c2.query("SELECT COUNT(*) FROM tx_iso;").await.unwrap();
    let cnt = b[0].column(0).as_any().downcast_ref::<Int64Array>().unwrap();
    assert_eq!(cnt.value(0), 0, "abandoned transaction must roll back");

    // c2 can still run its own transaction cleanly
    assert_eq!(c2.exec("BEGIN TRANSACTION;").await.unwrap().1, "OK");
    assert_eq!(c2.exec("INSERT INTO tx_iso VALUES (2);").await.unwrap().1, "OK");
    assert_eq!(c2.exec("COMMIT;").await.unwrap().1, "OK");

    let b = c2.query("SELECT COUNT(*) FROM tx_iso;").await.unwrap();
    let cnt = b[0].column(0).as_any().downcast_ref::<Int64Array>().unwrap();
    assert_eq!(cnt.value(0), 1);
}

#[tokio::test]
async fn concurrency_bound_and_auth_while_saturated() {
    let server = TestServer::spawn(&["--max-concurrent-queries", "2", "--passwd", "pw123"])
        .await
        .expect("spawn server");

    // Launch 4 concurrent slow queries; all must complete without error.
    let mut handles = Vec::new();
    for i in 0..4 {
        let mut c = server.connect().await.expect("connect");
        c.send_auth("pw123").await.expect("auth");
        let auth_b = c.read_ipc_stream().await.expect("auth resp");
        assert_eq!(extract_status(&auth_b).unwrap().1, "OK");

        handles.push(tokio::spawn(async move {
            let batches = c
                .query(&format!("SELECT COUNT(*) + {i} AS res FROM range(3000000);"))
                .await
                .expect("slow query");
            let col = batches[0].column(0).as_any().downcast_ref::<Int64Array>().unwrap();
            col.value(0)
        }));
    }

    // While queries are in flight, a fresh connection must still authenticate without
    // being blocked by the query semaphore.
    let mut auth_client = server.connect().await.expect("connect auth client");
    auth_client.send_auth("pw123").await.expect("send auth");
    let auth_resp = timeout(Duration::from_secs(2), auth_client.read_ipc_stream())
        .await
        .expect("auth must not stall behind query semaphore")
        .expect("read auth");
    assert_eq!(extract_status(&auth_resp).unwrap().1, "OK");

    for (i, h) in handles.into_iter().enumerate() {
        let val = h.await.expect("join");
        assert_eq!(val, 3_000_000 + i as i64);
    }
}

#[tokio::test]
async fn large_result_streams_progressively_and_survives_mid_stream_disconnect() {
    let server = TestServer::spawn(&[]).await.expect("spawn server");

    // 1. Progressive streaming: first bytes arrive immediately while generating 200k rows.
    let mut c = server.connect().await.expect("connect");
    c.send_frame("q:SELECT range AS id, repeat('x', 64) AS pad FROM range(200000);")
        .await
        .expect("send large query");

    let mut first_chunk = [0u8; 8];
    timeout(Duration::from_secs(5), c.stream.read_exact(&mut first_chunk))
        .await
        .expect("first bytes should arrive progressively")
        .expect("read first header");
    assert_eq!(u32::from_le_bytes(first_chunk[0..4].try_into().unwrap()), 0xFFFF_FFFF);

    // 2. Abandon the connection mid-result and also abandon another connection mid-request.
    drop(c);

    let mut partial = server.connect().await.expect("connect partial");
    partial
        .send_raw(b"$50\r\nq:SELECT 1")
        .await
        .expect("send partial frame");
    drop(partial);

    // 3. A new connection must still succeed cleanly.
    let mut fresh = server.connect().await.expect("connect fresh");
    let b = fresh.query("SELECT 555 AS ok;").await.expect("fresh query");
    let col = b[0].column(0).as_any().downcast_ref::<Int32Array>().unwrap();
    assert_eq!(col.value(0), 555);
}

#[tokio::test]
async fn bind_failure_exits_nonzero() {
    let server = TestServer::spawn(&[]).await.expect("spawn first server");
    let home_dir = common::db_home_dir().await.expect("db home dir");

    let out = std::process::Command::new(env!("CARGO_BIN_EXE_luna"))
        .arg("--api-host-port")
        .arg(&server.addr)
        .arg("--db-home-dir")
        .arg(home_dir)
        .output()
        .expect("spawn second server");

    assert!(!out.status.success(), "second server on in-use port must exit non-zero");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("failed to bind") || stderr.contains("Address already in use"),
        "expected bind error in stderr, got: {stderr}"
    );
}

#[tokio::test]
async fn resource_control_flags_apply_and_create_temp_directory() {
    let base = std::env::temp_dir().join(format!("luna-it-res-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let nested_tmp = base.join("nested").join("spill");
    let nested_tmp_str = nested_tmp.to_str().unwrap();

    let server = TestServer::spawn(&[
        "--memory-limit",
        "512MiB",
        "--temp-directory",
        nested_tmp_str,
        "--max-temp-directory-size",
        "2GiB",
        "--duckdb-threads",
        "2",
    ])
    .await
    .expect("spawn server with resource controls");

    assert!(nested_tmp.is_dir(), "expected nested temp directory to be created");

    let mut client = server.connect().await.expect("connect");
    let batches = client
        .query(
            "SELECT \
                CAST(current_setting('memory_limit') AS VARCHAR), \
                CAST(current_setting('temp_directory') AS VARCHAR), \
                CAST(current_setting('max_temp_directory_size') AS VARCHAR), \
                CAST(current_setting('threads') AS VARCHAR);",
        )
        .await
        .expect("query current_setting");

    assert_eq!(batches.len(), 1);
    let get_str = |col: usize| {
        batches[0]
            .column(col)
            .as_any()
            .downcast_ref::<StringArray>()
            .expect("StringArray")
            .value(0)
            .to_string()
    };

    let mem = get_str(0);
    let temp = get_str(1);
    let max_temp = get_str(2);
    let threads = get_str(3);

    assert!(mem.contains("512"), "unexpected memory_limit: {mem}");
    assert_eq!(temp, nested_tmp_str);
    assert!(max_temp.contains("2"), "unexpected max_temp_directory_size: {max_temp}");
    assert_eq!(threads, "2");

    drop(client);
    drop(server);
    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn invalid_resource_control_flags_exit_nonzero_before_bind() {
    let home_dir = common::db_home_dir().await.expect("db home dir");
    let regular_file = std::env::temp_dir().join(format!("luna-it-regfile-{}", std::process::id()));
    std::fs::write(&regular_file, b"not a dir").expect("create regular file");
    let regular_file_str = regular_file.to_str().unwrap();

    let cases: Vec<(&str, Vec<&str>, &str)> = vec![
        ("invalid memory_limit", vec!["--memory-limit", "not-a-size"], "memory"),
        (
            "invalid max_temp_directory_size",
            vec!["--max-temp-directory-size", "invalid"],
            "temp",
        ),
        ("zero duckdb_threads", vec!["--duckdb-threads", "0"], "at least 1"),
        (
            "regular file temp_directory",
            vec!["--temp-directory", regular_file_str],
            "not a directory",
        ),
    ];

    for (label, extra, expected_substr) in cases {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_luna"))
            .arg("--api-host-port")
            .arg("127.0.0.1:0")
            .arg("--db-home-dir")
            .arg(home_dir)
            .args(&extra)
            .env("RUST_LOG", "info")
            .output()
            .expect("run luna");

        assert!(!out.status.success(), "{label}: expected non-zero exit");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            !stderr.contains("listening from"),
            "{label}: must not bind TCP listener; stderr:\n{stderr}"
        );
        assert!(
            stderr.to_lowercase().contains(expected_substr),
            "{label}: expected {expected_substr:?} in stderr, got:\n{stderr}"
        );
    }

    let _ = std::fs::remove_file(&regular_file);
}

#[tokio::test]
async fn startup_logs_effective_duckdb_resource_settings() {
    let server = TestServer::spawn(&[]).await.expect("spawn server");
    let _client = server.connect().await.expect("connect");
    let stderr = server.stop_and_read_stderr();

    for needle in [
        "memory_limit=",
        "temp_directory=",
        "max_temp_directory_size=",
        "threads=",
    ] {
        assert!(
            stderr.contains(needle),
            "expected {needle:?} in startup log, got:\n{stderr}"
        );
    }
}

#[tokio::test]
async fn offline_extensions_missing_extension_exits_nonzero_before_bind() {
    let empty_dir = std::env::temp_dir().join(format!("luna-it-offline-empty-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&empty_dir);
    std::fs::create_dir_all(&empty_dir).expect("create empty ext dir");
    let empty_dir_str = empty_dir.to_str().unwrap();

    let out = std::process::Command::new(env!("CARGO_BIN_EXE_luna"))
        .arg("--api-host-port")
        .arg("127.0.0.1:0")
        .arg("--db-home-dir")
        .arg(empty_dir_str)
        .arg("--offline-extensions")
        .arg("--extension-directory")
        .arg(empty_dir_str)
        .arg("--extensions")
        .arg("httpfs")
        .env("RUST_LOG", "info")
        .output()
        .expect("run luna in offline mode");

    let _ = std::fs::remove_dir_all(&empty_dir);

    assert!(
        !out.status.success(),
        "expected non-zero exit when extension is missing in offline mode"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("httpfs"),
        "expected missing extension name in stderr, got:\n{stderr}"
    );
    assert!(
        !stderr.contains("listening from"),
        "must not bind TCP listener; stderr:\n{stderr}"
    );
}

#[tokio::test]
async fn init_sql_runs_before_accepting_clients_and_aborts_on_error() {
    let dir = std::env::temp_dir().join(format!("luna-it-init-sql-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create init sql dir");

    let good_sql = dir.join("good.sql");
    std::fs::write(
        &good_sql,
        "CREATE TABLE boot_items (id INTEGER, state VARCHAR);\nINSERT INTO boot_items VALUES (1, 'ready');\n",
    )
    .expect("write good init sql");

    let server = TestServer::spawn(&["--init-sql", good_sql.to_str().unwrap()])
        .await
        .expect("spawn server with init sql");
    let mut client = server.connect().await.expect("connect");
    let batches = client
        .query("SELECT id, state FROM boot_items;")
        .await
        .expect("query boot_items");
    assert_eq!(batches.len(), 1);
    let ids = batches[0]
        .column(0)
        .as_any()
        .downcast_ref::<Int32Array>()
        .expect("Int32Array");
    let states = batches[0]
        .column(1)
        .as_any()
        .downcast_ref::<StringArray>()
        .expect("StringArray");
    assert_eq!(ids.len(), 1);
    assert_eq!(ids.value(0), 1);
    assert_eq!(states.value(0), "ready");
    drop(client);
    drop(server);

    let home_dir = common::db_home_dir().await.expect("db home dir");
    let missing_sql = dir.join("does-not-exist.sql");
    let bad_sql = dir.join("bad.sql");
    std::fs::write(&bad_sql, "SELECT * FROM no_such_table_for_init;").expect("write bad init sql");

    for (label, path) in [("missing init-sql", &missing_sql), ("invalid init-sql", &bad_sql)] {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_luna"))
            .arg("--api-host-port")
            .arg("127.0.0.1:0")
            .arg("--db-home-dir")
            .arg(home_dir)
            .arg("--init-sql")
            .arg(path)
            .env("RUST_LOG", "info")
            .output()
            .expect("run luna with bad init sql");

        assert!(!out.status.success(), "{label}: expected non-zero exit");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            !stderr.contains("listening from"),
            "{label}: must not bind TCP listener; stderr:\n{stderr}"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn s3_credential_chain_creates_default_secret() {
    let ext_dir = std::env::temp_dir().join(format!("luna-it-s3-ext-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&ext_dir);
    std::fs::create_dir_all(&ext_dir).expect("create s3 ext dir");
    let ext_dir_str = ext_dir.to_str().unwrap().to_string();

    // Pre-install httpfs and aws outside TestServer::spawn's 5s startup timeout.
    let preinstall_dir = ext_dir_str.clone();
    tokio::task::spawn_blocking(move || {
        let cfg = duckdb::Config::default()
            .with("extension_directory", &preinstall_dir)
            .expect("set extension_directory");
        let conn = duckdb::Connection::open_in_memory_with_flags(cfg).expect("open duckdb");
        conn.execute("INSTALL httpfs;", duckdb::params![])
            .expect("install httpfs");
        conn.execute("INSTALL aws;", duckdb::params![]).expect("install aws");
    })
    .await
    .expect("preinstall task");

    let server = TestServer::spawn(&[
        "--extensions",
        "httpfs,aws",
        "--extension-directory",
        &ext_dir_str,
        "--s3-credential-chain",
        "--s3-region",
        "ap-southeast-5",
    ])
    .await
    .expect("spawn server with s3 credential chain");

    let mut client = server.connect().await.expect("connect");
    let batches = client
        .query(
            "SELECT name, type, provider, CAST(secret_string AS VARCHAR) \
             FROM duckdb_secrets() \
             WHERE name = 'luna_s3_default';",
        )
        .await
        .expect("query duckdb_secrets");

    assert_eq!(batches.len(), 1);
    let get_str = |col: usize| {
        batches[0]
            .column(col)
            .as_any()
            .downcast_ref::<StringArray>()
            .expect("StringArray")
            .value(0)
            .to_string()
    };

    assert_eq!(get_str(0), "luna_s3_default");
    assert_eq!(get_str(1), "s3");
    assert_eq!(get_str(2), "credential_chain");
    assert!(
        get_str(3).contains("ap-southeast-5"),
        "expected region in secret_string, got: {}",
        get_str(3)
    );

    drop(client);
    drop(server);
    let _ = std::fs::remove_dir_all(&ext_dir);
}

const SLOW_CPU_QUERY: &str = "SELECT COUNT(*) FROM range(50000) a, range(50000) b WHERE (a.range + b.range) % 7 = 0;";

#[tokio::test]
async fn query_timeout_interrupts_slow_query_and_keeps_connection_usable() {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_luna"))
        .arg("--query-timeout")
        .arg("0")
        .output()
        .expect("run luna with zero query timeout");
    assert!(!out.status.success(), "--query-timeout 0 must exit non-zero");

    let server = TestServer::spawn(&["--query-timeout", "1"])
        .await
        .expect("spawn server with query timeout");
    let mut client = server.connect().await.expect("connect");

    let batches = timeout(Duration::from_secs(5), client.query(SLOW_CPU_QUERY))
        .await
        .expect("timed-out query must return promptly")
        .expect("read timeout response");
    let (_, err) = extract_status(&batches).expect("timeout status batch");
    assert!(
        err.contains("timed out") && err.contains("1s"),
        "expected timeout error mentioning 1s, got: {err}"
    );

    let follow_up = client.query("SELECT 1;").await.expect("follow-up query");
    let col = follow_up[0]
        .column(0)
        .as_any()
        .downcast_ref::<Int32Array>()
        .expect("Int32Array");
    assert_eq!(col.value(0), 1);
}

#[tokio::test]
async fn query_timeout_allows_fast_query() {
    let server = TestServer::spawn(&["--query-timeout", "5"])
        .await
        .expect("spawn server with query timeout");
    let mut client = server.connect().await.expect("connect");

    let batches = client.query("SELECT 42 AS v;").await.expect("fast query");
    let col = batches[0]
        .column(0)
        .as_any()
        .downcast_ref::<Int32Array>()
        .expect("Int32Array");
    assert_eq!(col.value(0), 42);
}

#[tokio::test]
async fn client_disconnect_interrupts_query_and_releases_concurrency_slot() {
    let server = TestServer::spawn(&["--max-concurrent-queries", "1"])
        .await
        .expect("spawn server");
    let mut client_a = server.connect().await.expect("connect client a");
    let mut client_b = server.connect().await.expect("connect client b");

    client_a
        .send_frame(&format!("q:{SLOW_CPU_QUERY}"))
        .await
        .expect("send slow query");
    tokio::time::sleep(Duration::from_millis(150)).await;
    drop(client_a);

    let batches = timeout(Duration::from_secs(3), client_b.query("SELECT 1;"))
        .await
        .expect("client b must acquire released slot promptly")
        .expect("client b query");
    let col = batches[0]
        .column(0)
        .as_any()
        .downcast_ref::<Int32Array>()
        .expect("Int32Array");
    assert_eq!(col.value(0), 1);
}

#[tokio::test]
async fn pipelined_requests_preserved_during_disconnect_monitoring() {
    let server = TestServer::spawn(&[]).await.expect("spawn server");
    let mut client = server.connect().await.expect("connect");

    client
        .send_frame("q:SELECT COUNT(*) AS n FROM range(5000000);")
        .await
        .expect("send slow query a");
    tokio::time::sleep(Duration::from_millis(20)).await;
    client
        .send_frame("q:SELECT 999 AS n;")
        .await
        .expect("send fast query b");

    let b1 = client.read_ipc_stream().await.expect("response a");
    let b2 = client.read_ipc_stream().await.expect("response b");

    let c1 = b1[0].column(0).as_any().downcast_ref::<Int64Array>().unwrap();
    let c2 = b2[0].column(0).as_any().downcast_ref::<Int32Array>().unwrap();
    assert_eq!(c1.value(0), 5_000_000);
    assert_eq!(c2.value(0), 999);
}

async fn http_request(addr: &str, method: &str, path: &str) -> (String, String, String) {
    let mut stream = tokio::net::TcpStream::connect(addr).await.expect("connect health port");
    let req = format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).await.expect("write http request");
    let mut resp = Vec::new();
    timeout(Duration::from_secs(3), stream.read_to_end(&mut resp))
        .await
        .expect("read http response timeout")
        .expect("read http response");
    let text = String::from_utf8_lossy(&resp).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").expect("http header separator");
    let (status_line, headers) = head.split_once("\r\n").unwrap_or((head, ""));
    (status_line.to_string(), headers.to_string(), body.to_string())
}

#[tokio::test]
async fn health_and_readiness_endpoints_and_shutdown_transition() {
    let health_port = common::allocate_port().expect("allocate health port");
    let health_addr = format!("127.0.0.1:{health_port}");
    let server = TestServer::spawn(&["--health-host-port", &health_addr])
        .await
        .expect("spawn server with health endpoint");

    let (status, _, _) = http_request(&health_addr, "GET", "/healthz").await;
    assert!(status.contains("200"), "unexpected /healthz status: {status}");

    let (status, _, _) = http_request(&health_addr, "GET", "/readyz").await;
    assert!(status.contains("200"), "unexpected /readyz status: {status}");

    let (status, _, _) = http_request(&health_addr, "GET", "/does-not-exist").await;
    assert!(status.contains("404"), "unexpected 404 status: {status}");

    let (status, headers, _) = http_request(&health_addr, "POST", "/healthz").await;
    assert!(status.contains("405"), "unexpected 405 status: {status}");
    assert!(
        headers.to_lowercase().contains("allow: get"),
        "expected Allow: GET header, got:\n{headers}"
    );

    // Keep an in-flight query running so the process stays alive to observe /readyz -> 503.
    let mut client = server.connect().await.expect("connect sql client");
    client
        .send_frame(&format!("q:{SLOW_CPU_QUERY}"))
        .await
        .expect("send slow query");
    tokio::time::sleep(Duration::from_millis(150)).await;

    #[cfg(unix)]
    {
        let pid = server.child.id().to_string();
        let status = std::process::Command::new("kill")
            .args(["-TERM", &pid])
            .status()
            .expect("send SIGTERM");
        assert!(status.success(), "kill -TERM failed");

        let mut saw_503 = false;
        for _ in 0..40 {
            let (ready_status, _, _) = http_request(&health_addr, "GET", "/readyz").await;
            if ready_status.contains("503") {
                saw_503 = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(saw_503, "expected /readyz to transition to 503 on SIGTERM");

        let (health_status, _, _) = http_request(&health_addr, "GET", "/healthz").await;
        assert!(
            health_status.contains("200"),
            "expected /healthz to remain 200 while draining, got: {health_status}"
        );
    }

    drop(client);
}

#[tokio::test]
async fn metrics_endpoint_reports_counters_and_duckdb_memory() {
    let health_port = common::allocate_port().expect("allocate health port");
    let health_addr = format!("127.0.0.1:{health_port}");
    let server = TestServer::spawn(&["--health-host-port", &health_addr, "--max-concurrent-queries", "3"])
        .await
        .expect("spawn server with metrics");

    let mut client = server.connect().await.expect("connect");
    let _ = client.query("SELECT 1;").await.expect("ok query");
    let _ = client
        .query("SELECT * FROM table_does_not_exist_metrics;")
        .await
        .expect("err query");

    let (status, headers, body) = http_request(&health_addr, "GET", "/metrics").await;
    assert!(status.contains("200"), "unexpected /metrics status: {status}");
    assert!(
        headers.to_lowercase().contains("text/plain; version=0.0.4"),
        "unexpected content-type headers:\n{headers}"
    );

    for expected in [
        "luna_active_connections 1",
        "luna_active_queries 0",
        "luna_queued_queries 0",
        "luna_max_concurrent_queries 3",
        "luna_queries_total{status=\"ok\"} 1",
        "luna_queries_total{status=\"error\"} 1",
        "luna_queries_total{status=\"timeout\"} 0",
        "luna_queries_total{status=\"cancelled\"} 0",
    ] {
        assert!(body.contains(expected), "missing {expected:?} in:\n{body}");
    }

    let mem_line = body
        .lines()
        .find(|line| line.starts_with("luna_duckdb_memory_bytes "))
        .expect("missing luna_duckdb_memory_bytes line");
    let mem_val: u64 = mem_line
        .split_ascii_whitespace()
        .nth(1)
        .expect("mem value")
        .parse()
        .expect("non-negative u64");
    let _ = mem_val;
}

#[tokio::test]
async fn health_bind_failure_exits_nonzero() {
    let occupied = std::net::TcpListener::bind("127.0.0.1:0").expect("bind occupied port");
    let occupied_addr = occupied.local_addr().unwrap().to_string();
    let home_dir = common::db_home_dir().await.expect("db home dir");

    let out = std::process::Command::new(env!("CARGO_BIN_EXE_luna"))
        .arg("--api-host-port")
        .arg("127.0.0.1:0")
        .arg("--db-home-dir")
        .arg(home_dir)
        .arg("--health-host-port")
        .arg(&occupied_addr)
        .output()
        .expect("run luna with occupied health port");

    assert!(!out.status.success(), "occupied --health-host-port must exit non-zero");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("failed to bind") || stderr.contains("Address already in use"),
        "expected bind error in stderr, got:\n{stderr}"
    );
    drop(occupied);
}

struct TestPki {
    dir: std::path::PathBuf,
    ca_pem: String,
    server_cert_path: String,
    server_key_path: String,
    ca_path: String,
    client_cert_pem: String,
    client_key_pem: String,
    untrusted_cert_pem: String,
    untrusted_key_pem: String,
}

impl Drop for TestPki {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn generate_test_pki(label: &str) -> TestPki {
    use rcgen::{BasicConstraints, CertificateParams, IsCa, KeyPair, KeyUsagePurpose};

    let dir = std::env::temp_dir().join(format!("luna-it-tls-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create pki dir");

    let make_ca = || {
        let key = KeyPair::generate().expect("ca key");
        let mut params = CertificateParams::default();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        let cert = params.self_signed(&key).expect("ca cert");
        (cert, key)
    };

    let (ca_cert, ca_key) = make_ca();
    let (other_ca_cert, other_ca_key) = make_ca();

    let server_key = KeyPair::generate().expect("server key");
    let server_params =
        CertificateParams::new(vec!["localhost".to_string(), "127.0.0.1".to_string()]).expect("server params");
    let server_cert = server_params
        .signed_by(&server_key, &ca_cert, &ca_key)
        .expect("server cert");

    let client_key = KeyPair::generate().expect("client key");
    let client_params = CertificateParams::new(vec!["luna-client".to_string()]).expect("client params");
    let client_cert = client_params
        .signed_by(&client_key, &ca_cert, &ca_key)
        .expect("client cert");

    let untrusted_key = KeyPair::generate().expect("untrusted key");
    let untrusted_params = CertificateParams::new(vec!["evil-client".to_string()]).expect("untrusted params");
    let untrusted_cert = untrusted_params
        .signed_by(&untrusted_key, &other_ca_cert, &other_ca_key)
        .expect("untrusted cert");

    let server_cert_path = dir.join("server.pem");
    let server_key_path = dir.join("server.key");
    let ca_path = dir.join("ca.pem");
    let ca_pem = ca_cert.pem();

    std::fs::write(&server_cert_path, server_cert.pem()).expect("write server cert");
    std::fs::write(&server_key_path, server_key.serialize_pem()).expect("write server key");
    std::fs::write(&ca_path, &ca_pem).expect("write ca cert");

    TestPki {
        dir,
        ca_pem,
        server_cert_path: server_cert_path.to_string_lossy().into_owned(),
        server_key_path: server_key_path.to_string_lossy().into_owned(),
        ca_path: ca_path.to_string_lossy().into_owned(),
        client_cert_pem: client_cert.pem(),
        client_key_pem: client_key.serialize_pem(),
        untrusted_cert_pem: untrusted_cert.pem(),
        untrusted_key_pem: untrusted_key.serialize_pem(),
    }
}

async fn connect_tls(
    addr: &str,
    ca_pem: &str,
    client_identity: Option<(&str, &str)>,
) -> std::io::Result<TestClient<tokio_rustls::client::TlsStream<tokio::net::TcpStream>>> {
    use rustls::{ClientConfig, RootCertStore, pki_types::ServerName};
    use std::{io::Cursor, sync::Arc};
    use tokio_rustls::TlsConnector;

    let mut roots = RootCertStore::empty();
    let ca_certs: Vec<_> = rustls_pemfile::certs(&mut Cursor::new(ca_pem.as_bytes()))
        .collect::<Result<_, _>>()
        .expect("parse ca pem");
    roots.add_parsable_certificates(ca_certs);

    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("tls versions")
        .with_root_certificates(roots);

    let config = match client_identity {
        Some((cert_pem, key_pem)) => {
            let certs: Vec<_> = rustls_pemfile::certs(&mut Cursor::new(cert_pem.as_bytes()))
                .collect::<Result<_, _>>()
                .expect("parse client cert");
            let key = rustls_pemfile::private_key(&mut Cursor::new(key_pem.as_bytes()))
                .expect("parse client key")
                .expect("client key present");
            builder.with_client_auth_cert(certs, key).expect("client auth config")
        }
        None => builder.with_no_client_auth(),
    };

    let connector = TlsConnector::from(Arc::new(config));
    let tcp = tokio::net::TcpStream::connect(addr).await?;
    let server_name = ServerName::try_from("localhost").expect("server name");
    let tls = connector.connect(server_name, tcp).await?;
    Ok(TestClient { stream: tls })
}

#[tokio::test]
async fn tls_and_mtls_connections_and_plaintext_isolation() {
    let pki = generate_test_pki("tls-mtls");

    // 1. Server-only TLS + AUTH + plaintext & stalled peer isolation.
    let tls_server = TestServer::spawn(&[
        "--tls-cert",
        &pki.server_cert_path,
        "--tls-key",
        &pki.server_key_path,
        "--passwd",
        "tlspw",
    ])
    .await
    .expect("spawn tls server");

    // Hold open a stalled TCP connection that never sends a TLS ClientHello.
    let _stalled = tokio::net::TcpStream::connect(&tls_server.addr)
        .await
        .expect("connect stalled peer");

    // Plaintext client sending raw RESP bytes must be closed cleanly.
    let mut plain = tls_server.connect().await.expect("connect plaintext peer");
    let _ = plain.send_raw(b"$11\r\nq:SELECT 1;\r\n").await;
    let mut plain_buf = Vec::new();
    let plain_res = timeout(Duration::from_secs(3), plain.stream.read_to_end(&mut plain_buf)).await;
    assert!(
        plain_res.is_ok(),
        "plaintext connection to TLS listener must fail/close cleanly"
    );

    // Valid TLS client must still authenticate, execute, and query unaffected.
    let mut tls_client = timeout(Duration::from_secs(5), connect_tls(&tls_server.addr, &pki.ca_pem, None))
        .await
        .expect("tls connect timeout")
        .expect("tls connect");
    tls_client.send_auth("tlspw").await.expect("send auth");
    let auth_batches = tls_client.read_ipc_stream().await.expect("read auth");
    assert_eq!(extract_status(&auth_batches).unwrap().1, "OK");

    assert_eq!(
        tls_client.exec("CREATE TABLE tls_t (v INTEGER);").await.unwrap().1,
        "OK"
    );
    assert_eq!(tls_client.exec("INSERT INTO tls_t VALUES (7);").await.unwrap().1, "OK");
    let b = tls_client.query("SELECT v FROM tls_t;").await.expect("tls query");
    let col = b[0].column(0).as_any().downcast_ref::<Int32Array>().unwrap();
    assert_eq!(col.value(0), 7);
    drop(tls_client);
    drop(tls_server);

    // 2. Mutual TLS: valid client succeeds, missing and untrusted client certs rejected.
    let mtls_server = TestServer::spawn(&[
        "--tls-cert",
        &pki.server_cert_path,
        "--tls-key",
        &pki.server_key_path,
        "--tls-client-ca",
        &pki.ca_path,
    ])
    .await
    .expect("spawn mtls server");

    let mut valid_client = connect_tls(
        &mtls_server.addr,
        &pki.ca_pem,
        Some((&pki.client_cert_pem, &pki.client_key_pem)),
    )
    .await
    .expect("valid mtls connect");
    let b = valid_client.query("SELECT 123;").await.expect("valid mtls query");
    assert_eq!(
        b[0].column(0).as_any().downcast_ref::<Int32Array>().unwrap().value(0),
        123
    );

    // Missing client cert fails at handshake or first read (TLS 1.3 alert).
    let no_cert_ok = match connect_tls(&mtls_server.addr, &pki.ca_pem, None).await {
        Err(_) => false,
        Ok(mut c) => c.query("SELECT 1;").await.is_ok(),
    };
    assert!(!no_cert_ok, "mTLS must reject client with no certificate");

    // Untrusted client cert fails at handshake or first read (TLS 1.3 alert).
    let untrusted_ok = match connect_tls(
        &mtls_server.addr,
        &pki.ca_pem,
        Some((&pki.untrusted_cert_pem, &pki.untrusted_key_pem)),
    )
    .await
    {
        Err(_) => false,
        Ok(mut c) => c.query("SELECT 1;").await.is_ok(),
    };
    assert!(!untrusted_ok, "mTLS must reject client with untrusted certificate");

    // Sibling valid mTLS client remains unaffected.
    let mut sibling = connect_tls(
        &mtls_server.addr,
        &pki.ca_pem,
        Some((&pki.client_cert_pem, &pki.client_key_pem)),
    )
    .await
    .expect("sibling mtls connect");
    let b = sibling.query("SELECT 456;").await.expect("sibling mtls query");
    assert_eq!(
        b[0].column(0).as_any().downcast_ref::<Int32Array>().unwrap().value(0),
        456
    );
}

#[tokio::test]
async fn invalid_tls_config_exits_nonzero_before_bind() {
    let pki = generate_test_pki("invalid-cfg");
    let home_dir = common::db_home_dir().await.expect("db home dir");
    let bad_pem = pki.dir.join("bad.pem");
    std::fs::write(&bad_pem, b"not valid pem").expect("write bad pem");
    let bad_pem_s = bad_pem.to_str().unwrap();

    let cases: Vec<(&str, Vec<&str>)> = vec![
        ("cert without key", vec!["--tls-cert", &pki.server_cert_path]),
        ("key without cert", vec!["--tls-key", &pki.server_key_path]),
        ("ca without cert/key", vec!["--tls-client-ca", &pki.ca_path]),
        (
            "bad cert pem",
            vec!["--tls-cert", bad_pem_s, "--tls-key", &pki.server_key_path],
        ),
        (
            "bad key pem",
            vec!["--tls-cert", &pki.server_cert_path, "--tls-key", bad_pem_s],
        ),
        (
            "bad ca pem",
            vec![
                "--tls-cert",
                &pki.server_cert_path,
                "--tls-key",
                &pki.server_key_path,
                "--tls-client-ca",
                bad_pem_s,
            ],
        ),
    ];

    for (label, extra) in cases {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_luna"))
            .arg("--api-host-port")
            .arg("127.0.0.1:0")
            .arg("--db-home-dir")
            .arg(home_dir)
            .args(&extra)
            .env("RUST_LOG", "info")
            .output()
            .expect("run luna with invalid tls config");

        assert!(!out.status.success(), "{label}: expected non-zero exit");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            !stderr.contains("listening from"),
            "{label}: must not bind TCP listener; stderr:\n{stderr}"
        );
    }
}

#[cfg(not(feature = "hedge"))]
#[tokio::test]
async fn no_hedge_feature_rejects_hedge_db_and_runs_standalone() {
    let home_dir = common::db_home_dir().await.expect("db home dir");

    let out = std::process::Command::new(env!("CARGO_BIN_EXE_luna"))
        .arg("--api-host-port")
        .arg("127.0.0.1:0")
        .arg("--db-home-dir")
        .arg(home_dir)
        .arg("--hedge-db")
        .arg("projects/p/instances/i/databases/db")
        .env("RUST_LOG", "info")
        .output()
        .expect("run luna without hedge feature");

    assert!(
        !out.status.success(),
        "--hedge-db must exit non-zero without hedge feature"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("hedge"),
        "expected error mentioning hedge feature, got:\n{stderr}"
    );
    assert!(
        !stderr.contains("listening from"),
        "must not bind TCP listener; stderr:\n{stderr}"
    );

    let server = TestServer::spawn(&[]).await.expect("spawn standalone server");
    let mut client = server.connect().await.expect("connect");
    let batches = client.query("SELECT 1;").await.expect("query");
    let col = batches[0]
        .column(0)
        .as_any()
        .downcast_ref::<Int32Array>()
        .expect("Int32Array");
    assert_eq!(col.value(0), 1);
}
