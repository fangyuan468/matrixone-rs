use super::*;

// All database tests that execute native SQL share the process-wide result budget.
pub(super) static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
const COUNTERS: [&AtomicU64; 3] = [
    &DIRECT_COLUMN_STREAM_HITS,
    &ROW_FALLBACK_HITS,
    &MIDSTREAM_FALLBACK_HITS,
];
fn reset() {
    for c in COUNTERS {
        c.store(0, Ordering::Relaxed)
    }
}
pub(super) fn hits() -> [u64; 3] {
    COUNTERS.map(|c| c.load(Ordering::Relaxed))
}
fn open(request: Value) -> u64 {
    invoke(serde_json::from_value(request).unwrap()).unwrap()["handle"]
        .as_u64()
        .unwrap()
}
fn request(
    handle: u64,
    sql: &str,
    params: Vec<Cell>,
    prepared: bool,
    format: &str,
) -> Result<Vec<u8>> {
    invoke_envelope(Request::Execute {
        handle,
        sql: sql.into(),
        params,
        prepare: false,
        prepared_execution: prepared,
        prepared_id: None,
        result_format: Some(format.to_owned()),
    })
}
fn fetch(handle: u64) -> Vec<u8> {
    invoke_envelope(Request::Fetch { handle }).unwrap()
}
fn no_pending(handle: u64) {
    assert!(
        connection(handle)
            .unwrap()
            .pending
            .lock()
            .unwrap()
            .is_none()
    )
}
fn reference(handle: u64, sql: &str) -> Reply {
    connection(handle)
        .unwrap()
        .state
        .lock()
        .unwrap()
        .execute(sql, &[], false)
        .unwrap_or_else(|e| panic!("{sql}: {e:?}"))
}
fn direct(handle: u64, sql: &str, prepared: bool) -> Vec<usize> {
    direct_format(handle, sql, prepared, "typed_batch_or_json")
}
fn direct_format(handle: u64, sql: &str, prepared: bool, format: &str) -> Vec<usize> {
    let mut reply = reference(handle, sql);
    let status = TypedStatus::from_reply(&reply);
    reset();
    let schema = request(handle, sql, vec![], prepared, format).unwrap();
    assert_eq!(hits(), [1, 0, 0], "{sql}");
    assert_eq!(schema, typed_batch::encode_schema(&reply).unwrap(), "{sql}");
    let mut counts = Vec::new();
    let mut seq = 1;
    loop {
        let rest = typed_batch::detach_typed_batch(&mut reply).unwrap();
        counts.push(reply.rows.len());
        let frame = fetch(handle);
        assert!(
            frame == typed_batch::encode_batch(&reply, seq).unwrap(),
            "{sql} batch {seq}"
        );
        seq += 1;
        if let Some(next) = rest {
            reply = next
        } else {
            break;
        }
    }
    assert_eq!(fetch(handle), typed_batch::encode_status(status, seq));
    assert_eq!(fetch(handle), typed_batch::encode_end(seq + 1));
    no_pending(handle);
    eprintln!(
        "{sql:.110} prepared={prepared} hits={:?} batches={counts:?}",
        hits()
    );
    counts
}

fn row_path(handle: u64, sql: &str) {
    reset();
    let first = request(handle, sql, vec![], false, "typed_batch_or_json").unwrap();
    assert_eq!(hits(), [0, 1, 0], "{sql}");
    if first.starts_with(b"MORSBCH1") {
        while fetch(handle)[10] != 5 {}
    }
    no_pending(handle);
    eprintln!("{sql} hits={:?}", hits());
}
// Exercise a value error after a valid first row independently of schema rejection.
// A real BOOLEAN table cannot contain 2, so narrow only the test consumer's schema.
fn strict_invalid_value(handle: u64) {
    use mors_kernel::engine::{ChunkAction, Column, ColumnChunkView, ColumnResultSink};
    struct AsBoolean(typed_batch::TypedBatchSink);
    impl ColumnResultSink for AsBoolean {
        fn begin(&mut self, columns: &[Column]) -> bool {
            let mut column = columns[0].clone();
            column.kind = "boolean".into();
            assert!(self.0.begin(&[column]));
            true
        }
        fn push_chunk(&mut self, chunk: &ColumnChunkView<'_>) -> Result<ChunkAction> {
            self.0.push_chunk(chunk)
        }
        fn drain_rows(&mut self, _: &mut Reply) -> Result<()> {
            panic!("strict mode cannot fall back")
        }
    }
    let mut sink = AsBoolean(typed_batch::TypedBatchSink::new_strict());
    let e = connection(handle)
        .unwrap()
        .state
        .lock()
        .unwrap()
        .execute_with_sink("SELECT id FROM t ORDER BY id", &[], false, Some(&mut sink))
        .unwrap_err();
    assert_eq!((e.code, e.state), (1235, "0A000"));
    assert!(e.message.contains("boolean"));
    no_pending(handle);
}
fn big() -> Vec<Cell> {
    vec![Cell::Text("x".repeat(9 << 19))]
}
fn json_frames(handle: u64, sql: &str, format: &str) -> Vec<Vec<u8>> {
    let mut frames = vec![request(handle, sql, big(), false, format).unwrap()];
    while connection(handle)
        .unwrap()
        .pending
        .lock()
        .unwrap()
        .is_some()
    {
        frames.push(fetch(handle))
    }
    frames
}

fn fallback(handle: u64, sql: &str, count: usize, large: usize) {
    let expected = json_frames(handle, sql, "json");
    let before = reference(handle, "SELECT last_query_id(-1)").rows;
    reset();
    typed_batch::DRAIN_PREFIX.set((0, 0));
    let actual = json_frames(handle, sql, "typed_batch_or_json");
    let (sealed, partial) = typed_batch::DRAIN_PREFIX.get();
    assert_eq!((sealed, partial), if large == 2 { (0, 1) } else { (1, 1) });
    eprintln!("drain sealed={sealed} partial_rows={partial}");
    assert_eq!(hits(), [0, 0, 1]);
    assert_eq!(
        reference(handle, "SELECT last_query_id(-3)").rows,
        before,
        "only one statement in history"
    );
    assert!(actual == expected, "JSON changed after recovery");
    let mut n = 0;
    for bytes in actual {
        let reply: Value = serde_json::from_slice(&bytes).unwrap();
        for row in reply["value"]["rows"].as_array().unwrap() {
            n += 1;
            if n <= 2 || n == large {
                assert_eq!(
                    row[0]["value"],
                    if n == 1 {
                        "2026-12-23 09:02:03.123456"
                    } else {
                        "2026-12-23 10:03:04.654321"
                    }
                );
            }
            if n == large {
                assert_eq!(row[1]["value"].as_str().unwrap().len(), 9 << 19)
            }
        }
    }
    assert_eq!(n, count);
    eprintln!(
        "JSON equal, {n} rows, 4.5 MiB at {large}, +08:00 09:02:03.123456 10:03:04.654321 hits={:?}",
        hits()
    );
}

#[test]
fn column_result_paths() {
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let path = std::env::temp_dir().join(format!(
        "mors-columns-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = open(json!({"op":"engine_open","path":path}));
    let handle = open(json!({"op":"session_open","engine":engine}));
    let sql = |q: &str| reference(handle, q);
    let check = |q: &str| direct(handle, q, false);
    let rows = |q: &str| row_path(handle, q);
    rows("CREATE TABLE t(id INT PRIMARY KEY,k INT)");
    rows("INSERT INTO t VALUES (1,1),(2,1),(3,2)");
    rows("CREATE TABLE decimal_sales(id INT PRIMARY KEY, eligible INT, amount DECIMAL(10,2))");
    rows("INSERT INTO decimal_sales VALUES (1,1,1.25),(2,1,2.75),(3,0,9.00)");
    rows("UPDATE t SET k=k+1 WHERE id=1");
    assert_eq!(
        sql("SELECT k FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(2)]]
    );
    rows("DELETE FROM t WHERE id=3");
    assert_eq!(sql("SELECT id FROM t").rows.len(), 2);
    rows("SET wait_timeout=99");
    let plain = "SELECT id FROM t ORDER BY id";
    strict_invalid_value(handle);
    direct(handle, plain, true);
    sql("PREPARE ps FROM 'SELECT id FROM t ORDER BY id'");
    for q in [
        plain,
        "EXECUTE ps",
        "SELECT a.id FROM t a JOIN t b ON a.id=b.id ORDER BY a.id",
        "SELECT k,count(*) FROM t GROUP BY k ORDER BY k",
        "SELECT id FROM t ORDER BY k",
        "SELECT id,row_number() OVER (ORDER BY id) FROM t ORDER BY id",
        "SELECT id FROM t UNION SELECT id FROM t ORDER BY id",
        "SELECT result FROM generate_series(1,10) g",
        "SELECT id FROM (SELECT id FROM t) AS d ORDER BY id",
        "SELECT id FROM t WHERE id IN (SELECT id FROM t) ORDER BY id",
    ] {
        check(q);
    }
    for (prepared, statement) in [
        (
            false,
            "SELECT SUM(amount) FROM decimal_sales WHERE eligible>0",
        ),
        (
            true,
            "SELECT SUM(amount) FROM decimal_sales WHERE eligible>0",
        ),
    ] {
        if prepared {
            sql(
                "PREPARE decimal_sum FROM 'SELECT SUM(amount) FROM decimal_sales WHERE eligible>0'",
            );
        }
        assert_eq!(
            sql(statement).rows,
            vec![vec![Cell::Decimal("4.00".into())]]
        );
        direct_format(handle, statement, prepared, "typed_batch");
    }
    assert_eq!(
        sql("SELECT SUM(amount) FROM decimal_sales WHERE eligible>9").rows,
        vec![vec![Cell::Null]]
    );
    direct_format(
        handle,
        "SELECT SUM(amount) FROM decimal_sales WHERE eligible>9",
        false,
        "typed_batch",
    );
    direct_format(
        handle,
        "SELECT SUM(amount) FROM decimal_sales WHERE eligible>0 LIMIT 1",
        false,
        "typed_batch",
    );
    assert_eq!(check("SELECT id FROM t WHERE id=99"), [0]);
    let close_handle = open(json!({"op":"session_open","engine":engine}));
    request(close_handle, "SELECT 1", vec![], false, "typed_batch").unwrap();
    invoke(Request::SessionClose {
        handle: close_handle,
    })
    .unwrap();
    let empty_handle = open(json!({"op":"session_open","engine":engine}));
    request(
        empty_handle,
        "SELECT 1 WHERE 1 = 0",
        vec![],
        false,
        "typed_batch",
    )
    .unwrap();
    let empty_batch = fetch(empty_handle);
    assert_eq!(&empty_batch[..8], b"MORSBCH1");
    assert_eq!(empty_batch[10], 2);
    assert_eq!(
        u32::from_le_bytes(empty_batch[49..53].try_into().unwrap()),
        0
    );
    fetch(empty_handle);
    fetch(empty_handle);
    invoke(Request::SessionClose {
        handle: empty_handle,
    })
    .unwrap();
    sql("CREATE VIEW lock_v AS SELECT id FROM t");
    sql("BEGIN");
    for source in ["t", "lock_v", "(SELECT id FROM t) AS d"] {
        rows(&format!("SELECT id FROM {source} FOR UPDATE"));
        reset();
        let q = format!("SELECT id FROM {source} FOR SHARE");
        let e = request(handle, &q, vec![], false, "typed_batch_or_json").unwrap_err();
        assert_eq!((e.code, e.state), (1235, "0A000"));
        assert_eq!(hits(), [0, 0, 0]);
        no_pending(handle);
        eprintln!("{q} 1235/0A000 hits={:?}", hits());
    }
    check(plain);
    sql("ROLLBACK");
    rows("SET save_query_result=ON");
    rows("/* save_result */ SELECT id FROM t ORDER BY id");
    let Cell::Text(id) = &sql("SELECT last_query_id(-1)").rows[0][0] else {
        panic!()
    };
    assert_eq!(
        sql(&format!("SELECT * FROM result_scan('{id}') AS s")).rows,
        sql(plain).rows
    );
    check(plain);
    rows("SET save_query_result=OFF");
    sql("SET time_zone='+00:00'");
    sql(
        "CREATE TEMPORARY TABLE mixed(i INT,u BIGINT UNSIGNED,f DOUBLE,n DECIMAL(18,4),d DATE,dt DATETIME(6),ts TIMESTAMP(6),tm TIME(6),s TEXT,j JSON,b VARBINARY(4),v VECF32(2),w VECF64(2),tiny TINYINT UNSIGNED)",
    );
    sql(
        "INSERT INTO mixed VALUES(1,18446744073709551615,-0.0,-0.0123,'2000-02-29','2000-02-29 12:00:00','2026-12-23 01:02:03.123456','-12:34:56.123456','中文','{}',unhex('0080feff'),'[1.25,-0.0]','[16777217,1e-9]',255),(NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL)",
    );
    check("SELECT * FROM mixed");
    for (kind, n, split) in [("VECF32", 257, 256), ("VECF64", 129, 128)] {
        sql(&format!("CREATE TEMPORARY TABLE v{n}(v {kind}(4096))"));
        sql(&format!(
            "INSERT INTO v{n} SELECT '[{}0]' FROM generate_series(1,{n}) g",
            "1,".repeat(4095)
        ));
        assert_eq!(check(&format!("SELECT v FROM v{n}")), [split, 1]);
    }
    let multi = "SELECT repeat('a',60000) FROM generate_series(1,100) g";
    assert_eq!(check(multi), [69, 31]);
    assert_eq!(
        check(
            "SELECT repeat('a',60000),repeat('b',60000),repeat('c',60000) FROM generate_series(1,60) g"
        ),
        [46, 14]
    );
    let nulls = vec!["CAST(NULL AS SIGNED)"; 64].join(",");
    let many = format!("SELECT {nulls} FROM generate_series(1,16385) g");
    assert_eq!(check(&many), [16384, 1]);

    assert_eq!(
        check("SELECT CAST(NULL AS SIGNED) FROM generate_series(1,1048577) g"),
        [1048576, 1]
    );
    // Strict mode keeps the 128 MiB in-process quota while spilling completed
    // frames to the existing bounded temporary-file facility.  The complete
    // result must remain available through Fetch without changing frame shape.
    let large_strict = "SELECT repeat('a',60000) FROM generate_series(1,2300) g";
    let strict_result = request(handle, large_strict, vec![], false, "typed_batch");
    if std::env::var("MORS_SPILL_MAX_BYTES").ok().as_deref() == Some("1") {
        let error = strict_result.unwrap_err();
        assert_eq!((error.code, error.state), (1037, "HY001"));
        no_pending(handle);
        assert_eq!(typed_batch::pending_typed_bytes(), 0);
        invoke(Request::SessionClose { handle }).unwrap();
        invoke(Request::EngineClose { handle: engine }).unwrap();
        std::fs::remove_dir_all(path).unwrap();
        return;
    }
    let schema = strict_result.unwrap();
    assert!(schema.starts_with(b"MORSBCH1"));
    assert_eq!(schema[10], 1);
    let mut rows = 0usize;
    let mut frame_bytes = 0usize;
    loop {
        let frame = fetch(handle);
        match frame[10] {
            2 => {
                rows += u32::from_le_bytes(frame[49..53].try_into().unwrap()) as usize;
                frame_bytes += frame.len();
            }
            3 => {}
            5 => break,
            kind => panic!("unexpected typed frame kind {kind}"),
        }
    }
    assert_eq!(rows, 2300);
    assert_eq!(frame_bytes, 138_012_152);
    eprintln!("strict typed large result: rows={rows}, batch_bytes={frame_bytes}");
    no_pending(handle);
    let cancel_handle = open(json!({"op":"session_open","engine":engine}));
    request(cancel_handle, large_strict, vec![], false, "typed_batch").unwrap();
    assert!(typed_batch::pending_typed_bytes() > 0);
    invoke(Request::Cancel {
        handle: cancel_handle,
    })
    .unwrap();
    no_pending(cancel_handle);
    assert_eq!(typed_batch::pending_typed_bytes(), 0);
    let cancelled_fetch = invoke_envelope(Request::Fetch {
        handle: cancel_handle,
    })
    .unwrap_err();
    assert_eq!(
        (cancelled_fetch.code, cancelled_fetch.state),
        (1105, "HY000")
    );
    let replacement_schema =
        request(cancel_handle, "SELECT 7", vec![], false, "typed_batch").unwrap();
    assert_eq!(replacement_schema[10], 1);
    fetch(cancel_handle);
    fetch(cancel_handle);
    fetch(cancel_handle);
    no_pending(cancel_handle);
    invoke(Request::SessionClose {
        handle: cancel_handle,
    })
    .unwrap();
    let adaptive_error =
        request(handle, large_strict, vec![], false, "typed_batch_or_json").unwrap_err();
    assert_eq!((adaptive_error.code, adaptive_error.state), (1037, "HY001"));
    no_pending(handle);
    let too_wide = format!("SELECT {}", vec!["repeat('x',60000)"; 140].join(","));
    let e = request(handle, &too_wide, vec![], false, "typed_batch").unwrap_err();
    assert_eq!((e.code, e.state), (1037, "HY001"));
    no_pending(handle);
    let late = "SELECT repeat('a',60000) FROM generate_series(1,200) g";
    let quota =
        typed_batch::reserve_pending_typed_bytes_for_test(128 * 1024 * 1024 - 6 * 1024 * 1024);
    let e = request(handle, late, vec![], false, "typed_batch").unwrap_err();
    assert_eq!((e.code, e.state), (1037, "HY001"));
    no_pending(handle);
    drop(quota);
    sql("CREATE TEMPORARY TABLE times_t(id INT,ts TIMESTAMP(6),s TEXT)");
    sql("INSERT INTO times_t VALUES(1,'2026-12-23 01:02:03.123456','ok')");
    sql("INSERT INTO times_t VALUES(2,'2026-12-23 02:03:04.654321','second')");
    sql("SET time_zone='+08:00'");
    let pair = "SELECT ts,CASE WHEN id=2 THEN ? ELSE s END AS body FROM times_t ORDER BY id";
    fallback(handle, pair, 2, 2);
    sql("UPDATE mixed SET i=2 WHERE i IS NULL");
    let wide = "SELECT m.*,CASE WHEN t.id=2 THEN ? ELSE t.s END AS body FROM times_t t JOIN mixed m ON t.id=m.i ORDER BY t.id";
    let expected = json_frames(handle, wide, "json");
    reset();
    assert!(json_frames(handle, wide, "typed_batch_or_json") == expected);
    assert_eq!(hits(), [0, 0, 1]);
    sql("CREATE TEMPORARY TABLE unsupported(f FLOAT(6,2), ch CHAR(4), b BLOB)");
    sql("INSERT INTO unsupported VALUES(1.25, 'abc', 'xy')");
    check("SELECT ch, b FROM unsupported");
    for (q, code, state) in [
        (pair, 1037, "HY001"),
        ("SELECT f FROM unsupported", 1235, "0A000"),
    ] {
        let e = request(
            handle,
            q,
            if code == 1037 { big() } else { vec![] },
            false,
            "typed_batch",
        )
        .unwrap_err();
        assert_eq!((e.code, e.state), (code, state));
        no_pending(handle);
        eprintln!("strict {code}/{state}, no pending");
    }
    sql("UPDATE times_t SET id=72 WHERE id=2");
    sql(
        "INSERT INTO times_t SELECT result,'2026-12-23 10:03:04.654321',repeat('a',60000) FROM generate_series(2,71) g",
    );
    sql("INSERT INTO times_t VALUES(73,'2026-12-23 11:00:00','tail')");
    fallback(handle, &pair.replace("id=2", "id=72"), 73, 72);
    // The sealed prefix fits alone. The shared grant cannot accommodate
    // another copy while its source frame is still live.
    let held = 128 * 1024 * 1024 - 6 * 1024 * 1024;
    let quota = typed_batch::reserve_pending_typed_bytes_for_test(held);
    reset();
    typed_batch::DRAIN_PREFIX.set((0, 0));
    let error = request(
        handle,
        &pair.replace("id=2", "id=72"),
        big(),
        false,
        "typed_batch_or_json",
    )
    .unwrap_err();
    assert_eq!((error.code, error.state), (1037, "HY001"));
    assert_eq!(typed_batch::DRAIN_PREFIX.get(), (1, 1));
    assert_eq!(typed_batch::pending_typed_bytes(), held);
    no_pending(handle);
    drop(quota);
    fallback(handle, &pair.replace("id=2", "id=72"), 73, 72);
    // Interrupt after a completed chunk, before the result can be published.
    typed_batch::interrupt_after_chunk(connection(handle).unwrap().cancel.clone());
    let result = request(
        handle,
        "SELECT result FROM generate_series(1,5000) g",
        vec![],
        false,
        "typed_batch_or_json",
    );
    let buffer = response(result).unwrap();
    let error: Value = serde_json::from_slice(&buffers().unwrap().map[&buffer.token]).unwrap();
    assert_eq!(mors_buffer_free(buffer.token), 0);
    assert_eq!(error["error"]["code"], 1317);
    eprintln!("cancel after first chunk: 1317");
    no_pending(handle);
    invoke(Request::ResetCancel { handle }).unwrap();
    check(plain);
    let abandon_handle = open(json!({"op":"session_open","engine":engine}));
    let abandon_query = "SELECT repeat('a',60000) FROM generate_series(1,210) g";
    request(abandon_handle, abandon_query, vec![], false, "typed_batch").unwrap();
    let replacement = request(abandon_handle, "SELECT 7", vec![], false, "typed_batch").unwrap();
    assert_eq!(
        replacement,
        typed_batch::encode_schema(&reference(abandon_handle, "SELECT 7")).unwrap()
    );
    let replacement_reply = reference(abandon_handle, "SELECT 7");
    let replacement_status = TypedStatus::from_reply(&replacement_reply);
    assert_eq!(
        fetch(abandon_handle),
        typed_batch::encode_batch(&replacement_reply, 1).unwrap()
    );
    assert_eq!(
        fetch(abandon_handle),
        typed_batch::encode_status(replacement_status, 2)
    );
    assert_eq!(fetch(abandon_handle), typed_batch::encode_end(3));
    no_pending(abandon_handle);
    invoke(Request::SessionClose {
        handle: abandon_handle,
    })
    .unwrap();
    for disconnect in [false, true] {
        let conn = connection(handle).unwrap();
        request(handle, multi, vec![], false, "typed_batch_or_json").unwrap();
        let buf = response(Ok(fetch(handle))).unwrap();
        assert_eq!(mors_buffer_free(buf.token), 0);
        assert!(!buffers().unwrap().map.contains_key(&buf.token));
        assert!(matches!(
            conn.pending.lock().unwrap().as_ref().unwrap().payload,
            PendingPayload::PreEncodedBatches { .. }
        ));
        assert!(typed_batch::pending_typed_bytes() > 0);
        if disconnect {
            invoke(Request::SessionClose { handle }).unwrap();
        } else {
            invoke(Request::Cancel { handle }).unwrap();
            invoke(Request::ResetCancel { handle }).unwrap();
        }
        assert!(conn.pending.lock().unwrap().is_none());
        assert_eq!(typed_batch::pending_typed_bytes(), 0);
    }
    // Verify pending pre-encoded typed batch memory cap rejects oversized results
    // cleanly in both strict and adaptive modes without leaking quota.
    let cap_handle = invoke(Request::SessionOpen {
        engine,
        no_database: false,
        interactive: false,
    })
    .unwrap()["handle"]
        .as_u64()
        .unwrap();
    let quota = typed_batch::reserve_pending_typed_bytes_for_test(128 * 1024 * 1024 - 1);
    let multi_json = "SELECT repeat('a',60000) FROM generate_series(1,200) g";
    for (fmt, query) in [
        ("typed_batch", multi),
        ("typed_batch_or_json", multi),
        ("json", multi_json),
    ] {
        let e = request(cap_handle, query, vec![], false, fmt).unwrap_err();
        assert_eq!((e.code, e.state), (1037, "HY001"));
        no_pending(cap_handle);
        assert_eq!(typed_batch::pending_typed_bytes(), 128 * 1024 * 1024 - 1);
    }
    drop(quota);
    assert_eq!(typed_batch::pending_typed_bytes(), 0);
    invoke(Request::SessionClose { handle: cap_handle }).unwrap();
    invoke(Request::EngineClose { handle: engine }).unwrap();
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn cancel_before_execute_is_not_cleared_by_execute() {
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let path = std::env::temp_dir().join(format!(
        "mors-pre-cancel-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = invoke(Request::EngineOpen {
        path: path.to_string_lossy().into_owned(),
        transaction_isolation: None,
    })
    .unwrap()["handle"]
        .as_u64()
        .unwrap();
    let handle = invoke(Request::SessionOpen {
        engine,
        no_database: false,
        interactive: false,
    })
    .unwrap()["handle"]
        .as_u64()
        .unwrap();
    request(
        handle,
        "CREATE TABLE pre_cancelled(id INT)",
        vec![],
        false,
        "json",
    )
    .unwrap();
    invoke(Request::ResetCancel { handle }).unwrap();
    invoke(Request::Cancel { handle }).unwrap();
    let error = request(
        handle,
        "INSERT INTO pre_cancelled VALUES (1)",
        vec![],
        false,
        "json",
    )
    .unwrap_err();
    assert_eq!((error.code, error.state), (1317, "70100"));
    invoke(Request::ResetCancel { handle }).unwrap();
    assert!(
        reference(handle, "SELECT * FROM pre_cancelled")
            .rows
            .is_empty()
    );
    invoke(Request::SessionClose { handle }).unwrap();
    invoke(Request::EngineClose { handle: engine }).unwrap();
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn cancel_during_fetch_does_not_reinstall_pending() {
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let path = std::env::temp_dir().join(format!(
        "mors-fetch-cancel-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = invoke(Request::EngineOpen {
        path: path.to_string_lossy().into_owned(),
        transaction_isolation: None,
    })
    .unwrap()["handle"]
        .as_u64()
        .unwrap();
    for format in ["typed_batch", "json"] {
        let handle = invoke(Request::SessionOpen {
            engine,
            no_database: false,
            interactive: false,
        })
        .unwrap()["handle"]
            .as_u64()
            .unwrap();
        let query = "SELECT repeat('a',60000) FROM generate_series(1,400) g";
        assert!(
            !request(handle, query, vec![], false, format)
                .unwrap()
                .is_empty()
        );
        let connection = connection(handle).unwrap();
        assert!(connection.pending.lock().unwrap().is_some());
        let state = connection.state.lock().unwrap();
        let reader = std::thread::spawn(move || invoke_envelope(Request::Fetch { handle }));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
        while connection.pending.lock().unwrap().is_some() {
            assert!(
                std::time::Instant::now() < deadline,
                "Fetch did not take pending"
            );
            std::thread::yield_now();
        }
        cancel_connection(&connection).unwrap();
        assert!(connection.cancel.load(Ordering::Acquire));
        drop(state);
        assert!(
            reader.join().unwrap().is_err(),
            "{format}: Fetch returned a frame after Cancel"
        );
        assert!(connection.pending.lock().unwrap().is_none());
        assert!(invoke_envelope(Request::Fetch { handle }).is_err());
        invoke(Request::SessionClose { handle }).unwrap();
    }
    invoke(Request::EngineClose { handle: engine }).unwrap();
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn native_json_rows_hold_shared_quota_before_first_frame() {
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let path = std::env::temp_dir().join(format!("mors-json-quota-{}", std::process::id()));
    let engine = open(json!({"op":"engine_open","path":path}));
    let handle = open(json!({"op":"session_open","engine":engine}));
    let other = open(json!({"op":"session_open","engine":engine}));
    let quota = typed_batch::reserve_pending_typed_bytes_for_test(128 * 1024 * 1024 - 60000);
    let single_row = request(handle, "SELECT repeat('a',60000)", vec![], false, "json");
    assert_eq!(
        single_row.as_ref().err().map(|e| (e.code, e.state)),
        Some((1037, "HY001")),
        "native JSON must reserve even when the result fits one frame"
    );
    no_pending(handle);
    drop(quota);
    let wide = "SELECT result, repeat('a',60000) FROM generate_series(1,300) g";
    let first = request(handle, wide, vec![], false, "json").unwrap();
    let first_bytes = typed_batch::pending_typed_bytes();
    let mut previous_bytes = first_bytes;
    assert!(first_bytes > 8 * 1024 * 1024);
    request(other, "SELECT 9", vec![], false, "json").unwrap();
    assert_eq!(typed_batch::pending_typed_bytes(), first_bytes);
    let mut next = Some(first);
    let mut seen = 0;
    while let Some(frame) = next.take() {
        assert!(frame.len() <= MAX_RESPONSE);
        let frame: Value = serde_json::from_slice(&frame).unwrap();
        for row in frame["value"]["rows"].as_array().unwrap() {
            seen += 1;
            assert_eq!(row[0]["value"], seen);
            assert_eq!(row[1]["value"].as_str().unwrap().len(), 60000);
        }
        if frame["value"]["cursor"] == 1 {
            next = Some(fetch(handle));
            let remaining = typed_batch::pending_typed_bytes();
            assert!(remaining < previous_bytes);
            previous_bytes = remaining;
        }
    }
    assert_eq!(seen, 300);
    assert_eq!(typed_batch::pending_typed_bytes(), 0);
    for disconnect in [false, true] {
        request(handle, wide, vec![], false, "json").unwrap();
        assert!(typed_batch::pending_typed_bytes() != 0);
        invoke(if disconnect {
            Request::SessionClose { handle }
        } else {
            Request::Cancel { handle }
        })
        .unwrap();
        assert_eq!(typed_batch::pending_typed_bytes(), 0);
        if !disconnect {
            assert!(invoke_envelope(Request::Fetch { handle }).is_err());
            request(handle, "SELECT 9", vec![], false, "json").unwrap();
        }
    }
    invoke(Request::SessionClose { handle: other }).unwrap();
    invoke(Request::EngineClose { handle: engine }).unwrap();
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn native_json_late_oversize_fails_before_first_frame() {
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let path = std::env::temp_dir().join(format!("mors-json-wide-{}", std::process::id()));
    let engine = open(json!({"op":"engine_open","path":path}));
    let handle = open(json!({"op":"session_open","engine":engine}));
    let columns = vec!["CASE WHEN result=2 THEN repeat('a',60000) ELSE 'ok' END"; 140];
    let sql = format!("SELECT {} FROM generate_series(1,2) g", columns.join(","));
    for format in ["json", "typed_batch_or_json"] {
        let result = request(handle, &sql, vec![], false, format);
        let error = result.unwrap_err();
        assert_eq!((error.code, error.state), (1037, "HY001"), "{error:?}");
        assert_eq!(error.message, "serialized result exceeds 8 MiB", "{format}");
        no_pending(handle);
        assert_eq!(typed_batch::pending_typed_bytes(), 0);
    }
    request(handle, "SELECT 1", vec![], false, "json").unwrap();
    invoke(Request::SessionClose { handle }).unwrap();
    invoke(Request::EngineClose { handle: engine }).unwrap();
    std::fs::remove_dir_all(path).unwrap();
}
