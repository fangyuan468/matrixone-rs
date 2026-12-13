use crate::common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine, TransactionIsolation};
use parquet::{
    basic::{DecimalType, LogicalType, Repetition, TimeType, TimeUnit, Type as PhysicalType},
    data_type::{BoolType, ByteArray, ByteArrayType, DoubleType, Int32Type, Int64Type},
    file::writer::SerializedFileWriter,
    schema::types::{Type, TypePtr},
};
use std::{
    io::{Read, Write},
    net::TcpListener,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread::JoinHandle,
    time::Duration,
};

fn primitive(name: &str, physical: PhysicalType, logical: Option<LogicalType>) -> TypePtr {
    Arc::new(
        Type::primitive_type_builder(name, physical)
            .with_repetition(Repetition::REQUIRED)
            .with_logical_type(logical)
            .build()
            .unwrap(),
    )
}

fn typed_parquet() -> Vec<u8> {
    let doc_value = Type::primitive_type_builder("value", PhysicalType::BYTE_ARRAY)
        .with_repetition(Repetition::OPTIONAL)
        .with_logical_type(Some(LogicalType::String))
        .build()
        .unwrap();
    let fields = vec![
        primitive("id", PhysicalType::INT64, None),
        Arc::new(
            Type::primitive_type_builder("Name", PhysicalType::BYTE_ARRAY)
                .with_repetition(Repetition::OPTIONAL)
                .with_logical_type(Some(LogicalType::String))
                .build()
                .unwrap(),
        ),
        primitive("active", PhysicalType::BOOLEAN, None),
        primitive("score", PhysicalType::DOUBLE, None),
        Arc::new(
            Type::primitive_type_builder("amount", PhysicalType::INT64)
                .with_repetition(Repetition::REQUIRED)
                .with_logical_type(Some(LogicalType::Decimal(DecimalType {
                    scale: 2,
                    precision: 10,
                })))
                .with_precision(10)
                .with_scale(2)
                .build()
                .unwrap(),
        ),
        primitive("d", PhysicalType::INT32, Some(LogicalType::Date)),
        primitive(
            "dt",
            PhysicalType::INT64,
            Some(LogicalType::Timestamp(TimeType {
                is_adjusted_to_u_t_c: false,
                unit: TimeUnit::MICROS,
            })),
        ),
        primitive(
            "ts",
            PhysicalType::INT64,
            Some(LogicalType::Timestamp(TimeType {
                is_adjusted_to_u_t_c: true,
                unit: TimeUnit::MICROS,
            })),
        ),
        primitive(
            "tm",
            PhysicalType::INT64,
            Some(LogicalType::Time(TimeType {
                is_adjusted_to_u_t_c: false,
                unit: TimeUnit::MICROS,
            })),
        ),
        Arc::new(
            Type::group_type_builder("doc")
                .with_repetition(Repetition::OPTIONAL)
                .with_fields(vec![Arc::new(doc_value)])
                .build()
                .unwrap(),
        ),
        primitive("payload", PhysicalType::BYTE_ARRAY, None),
    ];
    let schema = Arc::new(
        Type::group_type_builder("schema")
            .with_fields(fields)
            .build()
            .unwrap(),
    );
    let mut writer = SerializedFileWriter::new(Vec::new(), schema, Default::default()).unwrap();
    let mut group = writer.next_row_group().unwrap();
    let instant = chrono::NaiveDate::from_ymd_opt(2024, 1, 2)
        .unwrap()
        .and_hms_micro_opt(3, 4, 5, 123_456)
        .unwrap();
    let micros = instant.and_utc().timestamp_micros();
    let days =
        (instant.date() - chrono::NaiveDate::from_ymd_opt(1970, 1, 1).unwrap()).num_days() as i32;
    let mut index = 0;
    while let Some(mut column) = group.next_column().unwrap() {
        match index {
            0 => column
                .typed::<Int64Type>()
                .write_batch(&[1, 2], None, None)
                .unwrap(),
            1 => column
                .typed::<ByteArrayType>()
                .write_batch(&[ByteArray::from("alpha")], Some(&[1, 0]), None)
                .unwrap(),
            2 => column
                .typed::<BoolType>()
                .write_batch(&[true, false], None, None)
                .unwrap(),
            3 => column
                .typed::<DoubleType>()
                .write_batch(&[1.5, -2.25], None, None)
                .unwrap(),
            4 => column
                .typed::<Int64Type>()
                .write_batch(&[12_345, 0], None, None)
                .unwrap(),
            5 => column
                .typed::<Int32Type>()
                .write_batch(&[days, 0], None, None)
                .unwrap(),
            6 => column
                .typed::<Int64Type>()
                .write_batch(&[micros, 0], None, None)
                .unwrap(),
            7 => column
                .typed::<Int64Type>()
                .write_batch(&[micros, 1_000_000], None, None)
                .unwrap(),
            8 => column
                .typed::<Int64Type>()
                .write_batch(&[45_296_123_456, 0], None, None)
                .unwrap(),
            9 => column
                .typed::<ByteArrayType>()
                .write_batch(&[ByteArray::from("x")], Some(&[2, 0]), None)
                .unwrap(),
            10 => column
                .typed::<ByteArrayType>()
                .write_batch(
                    &[ByteArray::from(vec![0, 1, 255]), ByteArray::from(vec![42])],
                    None,
                    None,
                )
                .unwrap(),
            _ => unreachable!(),
        };
        column.close().unwrap();
        index += 1;
    }
    assert_eq!(index, 11);
    group.close().unwrap();
    writer.into_inner().unwrap()
}

fn simple_parquet(ids: &[i64]) -> Vec<u8> {
    let schema = Arc::new(
        Type::group_type_builder("schema")
            .with_fields(vec![primitive("id", PhysicalType::INT64, None)])
            .build()
            .unwrap(),
    );
    let mut writer = SerializedFileWriter::new(Vec::new(), schema, Default::default()).unwrap();
    let mut group = writer.next_row_group().unwrap();
    let mut column = group.next_column().unwrap().unwrap();
    column
        .typed::<Int64Type>()
        .write_batch(ids, None, None)
        .unwrap();
    column.close().unwrap();
    assert!(group.next_column().unwrap().is_none());
    group.close().unwrap();
    writer.into_inner().unwrap()
}

fn file_load(path: &std::path::Path, table: &str) -> String {
    format!(
        "LOAD DATA INFILE {{'format'='parquet','filepath'='{}'}} INTO TABLE {table} PARALLEL 'TRUE'",
        path.display()
    )
}

#[test]
fn indexed_column_duplicate_parquet_keeps_engine_running() {
    let fixture = Fixture::new();
    let file = fixture.path.join("duplicates.parquet");
    std::fs::write(&file, simple_parquet(&[1, 2])).unwrap();
    let engine = Engine::open_service(
        &fixture.path.join("indexed-load"),
        TransactionIsolation::Snapshot,
        true,
    )
    .unwrap();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE t(id BIGINT PRIMARY KEY, v INT DEFAULT 1, KEY idx(v))",
    );
    assert_eq!(sql(&mut session, &file_load(&file, "t (id)")).affected, 2);
    for _ in 0..2 {
        let error = session
            .execute(&file_load(&file, "t (id)"), &[], false)
            .unwrap_err();
        assert_eq!(error.code, 1062, "{error:?}");
    }
    let conflict = fixture.path.join("conflict.parquet");
    std::fs::write(&conflict, simple_parquet(&[2])).unwrap();
    let error = session
        .execute(&file_load(&conflict, "t (id)"), &[], false)
        .unwrap_err();
    assert_eq!(error.code, 1062, "{error:?}");
    let batch = fixture.path.join("batch.parquet");
    std::fs::write(&batch, simple_parquet(&[4, 4])).unwrap();
    let error = session
        .execute(&file_load(&batch, "t (id)"), &[], false)
        .unwrap_err();
    assert_eq!(error.code, 1062, "{error:?}");
    sql(&mut session, "BEGIN");
    sql(&mut session, "INSERT INTO t VALUES (5, 1)");
    let private = fixture.path.join("private.parquet");
    std::fs::write(&private, simple_parquet(&[5])).unwrap();
    let error = session
        .execute(&file_load(&private, "t (id)"), &[], false)
        .unwrap_err();
    assert_eq!(error.code, 1062, "{error:?}");
    sql(&mut session, "ROLLBACK");
    let mut other = engine.session();
    sql(&mut other, "INSERT INTO t VALUES (3, 1)");
    assert_eq!(
        sql(&mut other, "SELECT id, v FROM t ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(1)],
            vec![Cell::Int(2), Cell::Int(1)],
            vec![Cell::Int(3), Cell::Int(1)]
        ]
    );
}

#[test]
fn service_column_parquet_load_and_rollback() {
    let fixture = Fixture::new();
    let db = fixture.path.join("column-load");
    let file = fixture.path.join("stage103.parquet");
    std::fs::write(&file, simple_parquet(&[1, 2, 3])).unwrap();
    {
        let engine = Engine::open_service(&db, TransactionIsolation::Snapshot, true).unwrap();
        let mut session = engine.session();
        sql(&mut session, "CREATE DATABASE s99_parquet");
        sql(&mut session, "USE s99_parquet");
        sql(&mut session, "CREATE TABLE loaded(id BIGINT PRIMARY KEY)");
        assert_eq!(sql(&mut session, &file_load(&file, "loaded")).affected, 3);
        assert_eq!(
            sql(&mut session, "SELECT id FROM loaded ORDER BY id").rows,
            vec![vec![Cell::Int(1)], vec![Cell::Int(2)], vec![Cell::Int(3)]]
        );
        assert_eq!(
            sql(&mut session, "SELECT count(*), sum(id) FROM loaded").rows,
            vec![vec![Cell::Int(3), Cell::Int(6)]]
        );
        assert!(
            session
                .execute(&file_load(&file, "loaded"), &[], false)
                .is_err()
        );
        sql(
            &mut session,
            "CREATE TABLE unique_loaded(id BIGINT PRIMARY KEY, v INT DEFAULT 1, UNIQUE KEY uniq(v))",
        );
        assert!(
            session
                .execute(&file_load(&file, "unique_loaded (id)"), &[], false)
                .is_err()
        );
        assert_eq!(
            sql(&mut session, "SELECT count(*) FROM unique_loaded").rows,
            vec![vec![Cell::Int(0)]]
        );
        let overflow = fixture.path.join("overflow.parquet");
        std::fs::write(&overflow, simple_parquet(&[i64::MAX])).unwrap();
        sql(
            &mut session,
            "CREATE TABLE narrow_loaded(id INT PRIMARY KEY)",
        );
        assert!(
            session
                .execute(&file_load(&overflow, "narrow_loaded"), &[], false)
                .is_err()
        );
        assert_eq!(
            sql(&mut session, "SELECT count(*) FROM narrow_loaded").rows,
            vec![vec![Cell::Int(0)]]
        );
        sql(
            &mut session,
            "CREATE TABLE rolled_back(id BIGINT PRIMARY KEY)",
        );
        sql(&mut session, "BEGIN");
        sql(&mut session, &file_load(&file, "rolled_back"));
        sql(&mut session, "ROLLBACK");
        assert_eq!(
            sql(&mut session, "SELECT count(*) FROM rolled_back").rows,
            vec![vec![Cell::Int(0)]]
        );
    }
    let engine = Engine::open_service(&db, TransactionIsolation::Snapshot, false).unwrap();
    let mut session = engine.session();
    sql(&mut session, "USE s99_parquet");
    assert_eq!(
        sql(&mut session, "SELECT id FROM loaded ORDER BY id").rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)], vec![Cell::Int(3)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT count(*) FROM rolled_back").rows,
        vec![vec![Cell::Int(0)]]
    );
}

#[test]
fn service_column_parquet_crash_recovery() {
    const CHILD_PATH: &str = "MORS_PARQUET_CRASH_TEST_PATH";
    if let Some(path) = std::env::var_os(CHILD_PATH) {
        let path = std::path::PathBuf::from(path);
        let engine =
            Engine::open_service(&path.join("db"), TransactionIsolation::Snapshot, false).unwrap();
        let mut session = engine.session();
        sql(&mut session, "BEGIN");
        sql(
            &mut session,
            &file_load(&path.join("input.parquet"), "loaded"),
        );
        if std::env::var_os("MORS_PARQUET_CRASH_COMMIT").is_some() {
            sql(&mut session, "COMMIT");
        }
        std::fs::write(path.join("ready"), b"ready").unwrap();
        loop {
            std::thread::park();
        }
    }
    for committed in [false, true] {
        let fixture = Fixture::new();
        let path = fixture.path.join("crash");
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("input.parquet"), simple_parquet(&[1, 2, 3])).unwrap();
        {
            let engine =
                Engine::open_service(&path.join("db"), TransactionIsolation::Snapshot, true)
                    .unwrap();
            sql(
                &mut engine.session(),
                "CREATE TABLE loaded(id BIGINT PRIMARY KEY)",
            );
        }
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .arg("--exact")
            .arg(crate::common::spawned_test_name(concat!(
                module_path!(),
                "::service_column_parquet_crash_recovery"
            )))
            .env(CHILD_PATH, &path)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        if committed {
            command.env("MORS_PARQUET_CRASH_COMMIT", "1");
        }
        let mut child = command.spawn().unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while !path.join("ready").exists() {
            assert!(
                child.try_wait().unwrap().is_none(),
                "child exited before checkpoint"
            );
            if std::time::Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("child did not reach checkpoint");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        child.kill().unwrap();
        child.wait().unwrap();
        let engine =
            Engine::open_service(&path.join("db"), TransactionIsolation::Snapshot, false).unwrap();
        let rows = sql(&mut engine.session(), "SELECT count(*) FROM loaded").rows;
        assert_eq!(rows, vec![vec![Cell::Int(if committed { 3 } else { 0 })]]);
    }
}

fn s3_load(endpoint: &str, table: &str) -> String {
    format!(
        "LOAD DATA URL S3OPTION {{\n  \"bucket\"='synthetic-bucket',\n  \"filepath\"='input.parquet',\n  \"format\"='parquet',\n  \"endpoint\"='{endpoint}',\n  \"region\"='us-east-1',\n  \"provider\"='minio',\n  \"access_key_id\"='synthetic-access',\n  \"secret_access_key\"='synthetic-secret'\n}}\nINTO TABLE `default`.`{table}`\nPARALLEL 'TRUE';"
    )
}

struct S3Server {
    endpoint: String,
    requests: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl S3Server {
    fn new(bytes: Vec<u8>, success: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let requests = requests.clone();
            let stop = stop.clone();
            std::thread::spawn(move || {
                while !stop.load(Ordering::Acquire) {
                    let (mut stream, _) = match listener.accept() {
                        Ok(connection) => connection,
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(5));
                            continue;
                        }
                        Err(error) => panic!("S3 accept failed: {error}"),
                    };
                    // The listener is nonblocking only for stop polling; macOS
                    // can return an accepted stream before its request is readable.
                    stream.set_nonblocking(false).unwrap();
                    stream
                        .set_read_timeout(Some(Duration::from_secs(2)))
                        .unwrap();
                    let mut request = Vec::new();
                    let mut buffer = [0u8; 1024];
                    while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                        let count = stream.read(&mut buffer).unwrap();
                        if count == 0 {
                            break;
                        }
                        request.extend_from_slice(&buffer[..count]);
                        assert!(request.len() <= 16_384);
                    }
                    requests.fetch_add(1, Ordering::AcqRel);
                    let response = if !success {
                        let body = b"<Error><Code>AccessDenied</Code></Error>";
                        format!(
                            "HTTP/1.1 403 Forbidden\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            String::from_utf8_lossy(body)
                        )
                        .into_bytes()
                    } else if request.starts_with(b"HEAD ") {
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nETag: \"stage99\"\r\nConnection: close\r\n\r\n",
                            bytes.len()
                        )
                        .into_bytes()
                    } else {
                        assert!(request.starts_with(b"GET "), "{request:?}");
                        let mut response = format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes 0-{}/{}\r\nETag: \"stage99\"\r\nConnection: close\r\n\r\n",
                            bytes.len(),
                            bytes.len() - 1,
                            bytes.len()
                        )
                        .into_bytes();
                        response.extend_from_slice(&bytes);
                        response
                    };
                    stream.write_all(&response).unwrap();
                }
            })
        };
        Self {
            endpoint,
            requests,
            stop,
            thread: Some(thread),
        }
    }

    fn requests(&self) -> usize {
        self.requests.load(Ordering::Acquire)
    }
}

impl Drop for S3Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.thread.take().unwrap().join().unwrap();
    }
}

#[test]
fn local_and_s3_parquet_share_typed_transactional_writes() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "SET time_zone='+08:00'");
    sql(
        &mut session,
        "CREATE TABLE typed(id BIGINT PRIMARY KEY,name VARCHAR(32),active BOOLEAN,score DOUBLE,amount DECIMAL(10,2),d DATE,dt DATETIME(6),ts TIMESTAMP(6),tm TIME(6),doc JSON,payload VARBINARY(16))",
    );
    let path = fixture.path.join("typed.parquet");
    std::fs::write(&path, typed_parquet()).unwrap();
    let load = file_load(&path, "typed");
    assert_eq!(session.execute(&load, &[], true).unwrap().affected, 0);
    assert!(sql(&mut session, "SELECT * FROM typed").rows.is_empty());

    sql(&mut session, "BEGIN");
    sql(&mut session, &load);
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM typed").rows[0][0],
        Cell::Int(2)
    );
    sql(&mut session, "ROLLBACK");
    assert!(sql(&mut session, "SELECT * FROM typed").rows.is_empty());
    assert_eq!(sql(&mut session, &load).affected, 2);
    let instant = "2024-01-02 03:04:05.123456";
    assert_eq!(
        sql(&mut session, "SELECT * FROM typed ORDER BY id").rows,
        vec![
            vec![
                Cell::Int(1),
                Cell::Text("alpha".into()),
                Cell::Int(1),
                Cell::Float(1.5),
                Cell::Decimal("123.45".into()),
                Cell::Date("2024-01-02".into()),
                Cell::DateTime(instant.into()),
                Cell::Timestamp("2024-01-02 11:04:05.123456".into()),
                Cell::Time(45_296_123_456),
                Cell::Json("{\"value\": \"x\"}".into()),
                Cell::Binary(vec![0, 1, 255]),
            ],
            vec![
                Cell::Int(2),
                Cell::Null,
                Cell::Int(0),
                Cell::Float(-2.25),
                Cell::Decimal("0.00".into()),
                Cell::Date("1970-01-01".into()),
                Cell::DateTime("1970-01-01 00:00:00.000000".into()),
                Cell::Timestamp("1970-01-01 08:00:01.000000".into()),
                Cell::Time(0),
                Cell::Null,
                Cell::Binary(vec![42]),
            ],
        ]
    );
    assert!(session.execute(&load, &[], false).is_err());
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM typed").rows[0][0],
        Cell::Int(2)
    );

    sql(&mut session, "CREATE TABLE s3_target LIKE typed");
    let server = S3Server::new(typed_parquet(), true);
    let remote = s3_load(&server.endpoint, "s3_target");
    session.execute(&remote, &[], true).unwrap();
    assert_eq!(server.requests(), 0);
    let prepare = format!("PREPARE parquet_load FROM '{}'", remote.replace('\'', "''"));
    sql(&mut session, &prepare);
    assert_eq!(server.requests(), 0);
    assert_eq!(sql(&mut session, "EXECUTE parquet_load").affected, 2);
    assert_eq!(server.requests(), 2);
    sql(&mut session, "DEALLOCATE PREPARE parquet_load");
    assert_eq!(
        sql(
            &mut session,
            "SELECT id,name,amount,ts FROM s3_target ORDER BY id"
        )
        .rows,
        sql(
            &mut session,
            "SELECT id,name,amount,ts FROM typed ORDER BY id"
        )
        .rows
    );
}

#[test]
fn permission_cancel_limits_and_errors_precede_or_hide_object_details() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut root = fixture.session();
    sql(
        &mut root,
        "CREATE ACCOUNT app ADMIN_NAME admin IDENTIFIED BY 'synthetic-password'",
    );
    let tenant = engine
        .internal_account_admin("app", "admin")
        .unwrap()
        .unwrap()
        .tenant;
    let mut admin = engine.session_for_tenant(tenant).unwrap();
    sql(&mut admin, "CREATE ROLE loader");
    sql(
        &mut admin,
        "CREATE USER u IDENTIFIED BY 'synthetic-password' DEFAULT ROLE loader",
    );
    sql(&mut admin, "CREATE TABLE items(id BIGINT PRIMARY KEY)");
    let identity = engine
        .internal_account_user("app", "u", None)
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(identity).unwrap();
    let server = S3Server::new(simple_parquet(&[1]), false);
    let remote = s3_load(&server.endpoint, "items");
    for prepare in [false, true] {
        let error = user.execute(&remote, &[], prepare).unwrap_err();
        assert_eq!(error.code, 20101, "{error:?}");
        assert_eq!(server.requests(), 0);
    }
    sql(&mut admin, "GRANT INSERT ON TABLE default.items TO loader");
    user.execute(&remote, &[], true).unwrap();
    assert_eq!(server.requests(), 0);
    let error = user.execute(&remote, &[], false).unwrap_err();
    assert_eq!(error.message, "LOAD DATA object request failed");
    for secret in [
        "synthetic-access",
        "synthetic-secret",
        "synthetic-bucket",
        &server.endpoint,
        "S3OPTION",
    ] {
        assert!(!error.message.contains(secret), "{error:?}");
    }
    assert!(server.requests() > 0);

    user.cancel.store(true, Ordering::Release);
    let error = user.execute(&remote, &[], false).unwrap_err();
    assert_eq!(
        (error.code, error.message.as_str()),
        (1317, "query interrupted")
    );
    user.cancel.store(false, Ordering::Release);

    let large = fixture.path.join("large.parquet");
    let file = std::fs::File::create(&large).unwrap();
    file.set_len(16 * 1024 * 1024 + 1).unwrap();
    drop(file);
    let error = admin
        .execute(&file_load(&large, "items"), &[], false)
        .unwrap_err();
    assert!(error.message.contains("16 MiB"), "{error:?}");
    assert!(sql(&mut admin, "SELECT * FROM items").rows.is_empty());

    let duplicate = fixture.path.join("duplicate.parquet");
    std::fs::write(&duplicate, simple_parquet(&[7, 7])).unwrap();
    let error = admin
        .execute(&file_load(&duplicate, "items"), &[], false)
        .unwrap_err();
    assert_eq!(error.code, 1062, "{error:?}");
    assert!(sql(&mut admin, "SELECT * FROM items").rows.is_empty());

    for statement in [
        "LOAD DATA LOCAL INFILE {'format'='parquet','filepath'='hidden'} INTO TABLE items",
        "LOAD DATA INFILE {'format'='csv','filepath'='hidden'} INTO TABLE items",
        "LOAD DATA URL S3OPTION {'format'='parquet','provider'='minio','endpoint'='http://127.0.0.1:9','region'='x','bucket'='hidden','filepath'='hidden','access_key_id'='hidden-access','secret_access_key'='hidden-secret','unknown'='hidden'} INTO TABLE items",
    ] {
        let error = admin.execute(statement, &[], false).unwrap_err();
        for hidden in ["hidden-access", "hidden-secret", "S3OPTION"] {
            assert!(!error.message.contains(hidden), "{statement}: {error:?}");
        }
    }
}
