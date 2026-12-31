use super::*;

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
    let mut reply = reference(handle, sql);
    let status = TypedStatus::from_reply(&reply);
    reset();
    let schema = request(handle, sql, vec![], prepared, "typed_batch_or_json").unwrap();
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
        fn drain_rows(&mut self, _: &mut Vec<Vec<Cell>>) -> Result<()> {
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
    let open = |v| {
        invoke(serde_json::from_value(v).unwrap()).unwrap()["handle"]
            .as_u64()
            .unwrap()
    };
    let engine = open(json!({"op":"engine_open","path":path}));
    let handle = open(json!({"op":"session_open","engine":engine}));
    let sql = |q: &str| reference(handle, q);
    let check = |q: &str| direct(handle, q, false);
    let rows = |q: &str| row_path(handle, q);
    rows("CREATE TABLE t(id INT PRIMARY KEY,k INT)");
    rows("INSERT INTO t VALUES (1,1),(2,1),(3,2)");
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
    let too_wide = format!("SELECT {}", vec!["repeat('x',60000)"; 140].join(","));
    let e = request(handle, &too_wide, vec![], false, "typed_batch").unwrap_err();
    assert_eq!((e.code, e.state), (1037, "HY001"));
    no_pending(handle);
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
    struct LimitReset;
    impl Drop for LimitReset {
        fn drop(&mut self) {
            typed_batch::set_pending_typed_limit_for_test(0);
        }
    }
    let _reset = LimitReset;
    typed_batch::set_pending_typed_limit_for_test(256 * 1024);
    let multi_json = "SELECT repeat('a',60000) FROM generate_series(1,200) g";
    for (fmt, query) in [
        ("typed_batch", multi),
        ("typed_batch_or_json", multi),
        ("json", multi_json),
    ] {
        let e = request(cap_handle, query, vec![], false, fmt).unwrap_err();
        assert_eq!((e.code, e.state), (1037, "HY001"));
        no_pending(cap_handle);
        assert_eq!(typed_batch::pending_typed_bytes(), 0);
    }
    drop(_reset);
    invoke(Request::SessionClose { handle: cap_handle }).unwrap();
    invoke(Request::EngineClose { handle: engine }).unwrap();
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn typed_streaming_reuses_worker_pool_threads() {
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let path = std::env::temp_dir().join(format!("mors-pool-reuse-{}", next_handle_id().unwrap()));
    let _ = std::fs::remove_dir_all(&path);
    let engine = invoke(Request::EngineOpen {
        path: path.to_string_lossy().into(),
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

    // Run more sequential typed_batch queries than MAX_TYPED_WORKERS and verify
    // worker threads are reused rather than spawned per query.
    let before = TYPED_WORKERS_SPAWNED_TOTAL.load(Ordering::Relaxed);
    for i in 0..(MAX_TYPED_WORKERS + 8) {
        let sql = format!("SELECT {i} AS n");
        let schema = request(handle, &sql, vec![], false, "typed_batch").unwrap();
        assert!(schema.starts_with(b"MORSBCH1"));
        while fetch(handle)[10] != 5 {}
        no_pending(handle);
    }
    let after = TYPED_WORKERS_SPAWNED_TOTAL.load(Ordering::Relaxed);
    assert!(
        after.saturating_sub(before) <= MAX_TYPED_WORKERS as u64,
        "expected bounded worker pool reuse, spawned {} threads",
        after.saturating_sub(before)
    );

    invoke(Request::SessionClose { handle }).unwrap();
    invoke(Request::EngineClose { handle: engine }).unwrap();
    std::fs::remove_dir_all(path).unwrap();
}
