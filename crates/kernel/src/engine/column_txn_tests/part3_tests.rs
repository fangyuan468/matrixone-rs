use super::*;

#[test]
fn column_sql_scalar_primary_types_mutate_and_reopen() {
    use crate::object_ids::{ColumnIdKind, reserve_column_ids};
    use crate::storage::{column_format, column_layout};
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!("column-primary-types-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    let cases = [
        ("decimal_key", "DECIMAL(12,2)", "-12.34", "23.45"),
        ("date_key", "DATE", "'2020-02-29'", "'2021-01-02'"),
        (
            "datetime_key",
            "DATETIME",
            "'2020-02-29 12:34:56'",
            "'2021-01-02 03:04:05'",
        ),
        (
            "timestamp_key",
            "TIMESTAMP",
            "'2020-02-29 12:34:56'",
            "'2021-01-02 03:04:05'",
        ),
        ("float_key", "FLOAT", "-1.5", "2.5"),
        ("text_key", "VARCHAR(30)", "'alpha'", "'beta'"),
    ];
    for (name, kind, first, second) in cases {
        sql(
            &mut session,
            &format!("CREATE TABLE {name}(id {kind} PRIMARY KEY, v INT)"),
        );
        sql(
            &mut session,
            &format!("INSERT INTO {name} VALUES({first},10),({second},20)"),
        );
        let keys = sql(&mut session, &format!("SELECT id FROM {name}")).rows;
        let snapshot = engine.db.begin_read().unwrap();
        let view = View::Read(&snapshot, 0, None);
        let _access = view.column_access();
        let schema = view.schema(&format!("default.{name}")).unwrap();
        let table = schema.id.unwrap();
        let read = ReadView::borrow_snapshot(&snapshot).unwrap();
        let versions = keys
            .iter()
            .map(|row| {
                let key = column_format::sort_key_field(&schema.fields[0].kind, &row[0]).unwrap();
                column_layout::lookup(
                    &read,
                    0,
                    table,
                    schema.primary_id.unwrap(),
                    &key,
                    100,
                    65536,
                )
                .unwrap()
                .unwrap()
            })
            .collect::<Vec<_>>();
        let reserve = |kind| *reserve_column_ids(&engine.db, kind, 1).unwrap().start();
        let block = reserve(ColumnIdKind::Block);
        let scope = reserve(ColumnIdKind::Generation);
        let txn = reserve(ColumnIdKind::Transaction);
        let candidate = column_layout::prepare_seal(
            &read,
            0,
            table,
            block,
            &schema.primary,
            &versions,
            column_layout::SealBudget {
                max_rows: 10,
                max_bytes: 65536,
                max_blocks: 10,
            },
        )
        .unwrap();
        assert!(matches!(
            column_layout::publish_seal(engine.db.begin_write().unwrap(), txn, scope, candidate),
            CommitOutcome::Committed(_)
        ));
        drop(_access);
        drop(read);
        drop(snapshot);
        assert_eq!(
            sql(
                &mut session,
                &format!("SELECT v FROM {name} WHERE id={first}")
            )
            .rows,
            vec![vec![Cell::Int(10)]]
        );
        sql(
            &mut session,
            &format!("UPDATE {name} SET v=11 WHERE id={first}"),
        );
        sql(
            &mut session,
            &format!("DELETE FROM {name} WHERE id={second}"),
        );
        assert_eq!(
            sql(&mut session, &format!("SELECT v FROM {name}")).rows,
            vec![vec![Cell::Int(11)]]
        );
    }
    drop(session);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    for (name, _, first, _) in cases {
        assert_eq!(
            sql(
                &mut session,
                &format!("SELECT v FROM {name} WHERE id={first}")
            )
            .rows,
            vec![vec![Cell::Int(11)]]
        );
    }
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_uses_existing_authorization() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!(
            "auth-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
    let engine = Engine::open(&path).unwrap();
    let mut admin = engine.session();
    sql(&mut admin, "CREATE ROLE r");
    sql(
        &mut admin,
        "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
    );
    sql(&mut admin, "GRANT ALL ON DATABASE default TO r");
    let identity = engine
        .internal_account_user("sys", "u", None)
        .unwrap()
        .unwrap()
        .session;
    let mut root = engine.session_for_user(identity).unwrap();
    sql(&mut root, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut root, "INSERT INTO t VALUES(1,10)");
    assert_eq!(
        sql(&mut root, "SELECT v FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(10)]]
    );
    sql(&mut admin, "CREATE ROLE restricted");
    sql(
        &mut admin,
        "CREATE USER denied IDENTIFIED BY 'synthetic' DEFAULT ROLE restricted",
    );
    let identity = engine
        .internal_account_user("sys", "denied", None)
        .unwrap()
        .unwrap()
        .session;
    let mut denied = engine.session_for_user(identity).unwrap();
    for statement in [
        "SELECT * FROM t",
        "INSERT INTO t VALUES(2,20)",
        "UPDATE t SET v=11 WHERE id=1",
        "DELETE FROM t WHERE id=1",
    ] {
        assert_eq!(
            denied.execute(statement, &[], false).unwrap_err().code,
            20101
        );
    }
    let load = "LOAD DATA LOCAL INFILE 'synthetic.csv' INTO TABLE t FIELDS TERMINATED BY ','";
    assert_eq!(denied.local_infile(load).unwrap_err().code, 20101);
    assert_eq!(
        denied
            .execute_local(load, Box::new(std::io::Cursor::new(b"2,20\n")))
            .unwrap_err()
            .code,
        20101
    );
    assert_eq!(
        sql(&mut root, "SELECT id,v FROM t").rows,
        vec![vec![Cell::Int(1), Cell::Int(10)]]
    );
    drop(denied);
    drop(root);
    drop(admin);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_read_snapshots_follow_isolation() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!(
            "isolation-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
    let engine = Engine::open(&path).unwrap();
    let mut writer = engine.session();
    let mut repeatable = engine.session();
    let mut committed = engine.session();
    sql(&mut writer, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut writer, "INSERT INTO t VALUES(1,10)");
    sql(
        &mut committed,
        "SET SESSION transaction_isolation = 'READ-COMMITTED'",
    );
    sql(&mut repeatable, "BEGIN");
    sql(&mut committed, "BEGIN");
    let initial = vec![vec![Cell::Int(1), Cell::Int(10)]];
    assert_eq!(
        sql(&mut repeatable, "SELECT id,v FROM t ORDER BY id").rows,
        initial
    );
    assert_eq!(
        sql(&mut committed, "SELECT id,v FROM t ORDER BY id").rows,
        initial
    );
    sql(&mut writer, "INSERT INTO t VALUES(2,20)");
    assert_eq!(
        sql(&mut repeatable, "SELECT id,v FROM t ORDER BY id").rows,
        initial
    );
    assert_eq!(
        sql(&mut committed, "SELECT id,v FROM t ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(10)],
            vec![Cell::Int(2), Cell::Int(20)]
        ]
    );
    sql(&mut repeatable, "ROLLBACK");
    sql(&mut committed, "ROLLBACK");
    drop(repeatable);
    drop(committed);
    drop(writer);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_transaction_failed_publication_reopens_without_rows() {
    use crate::storage::column_format::{KeyKind, table_prefix};
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!(
            "txn-failure-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE t(id INT PRIMARY KEY, v INT, UNIQUE KEY ix_v(v))",
    );
    sql(&mut session, "BEGIN");
    sql(&mut session, "INSERT INTO t VALUES(1,10),(2,20)");
    FAIL_COLUMN_SQL_BEFORE_PUBLISH.with(|armed| armed.set(true));
    let error = session.execute("COMMIT", &[], false).unwrap_err();
    assert!(!error.fatal);
    assert!(!engine.stopped.load(Ordering::Acquire));
    assert!(sql(&mut session, "SELECT id FROM t").rows.is_empty());
    sql(&mut session, "BEGIN");
    sql(&mut session, "INSERT INTO t VALUES(3,30)");
    sql(&mut session, "ROLLBACK");
    assert!(!FAIL_COLUMN_SQL_BEFORE_PUBLISH.with(|armed| armed.get()));
    drop(session);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    assert!(sql(&mut session, "SELECT id,v FROM t").rows.is_empty());
    assert!(
        sql(&mut session, "SELECT id FROM t WHERE v=10")
            .rows
            .is_empty()
    );
    let snapshot = engine.db.begin_read().unwrap();
    let catalog = snapshot.open_table(CATALOG).unwrap();
    let encoded = catalog.get("default.t").unwrap().unwrap();
    let schema: crate::types::Schema = serde_json::from_slice(encoded.value()).unwrap();
    for kind in [KeyKind::Row, KeyKind::Index] {
        let prefix = table_prefix(kind, 0, schema.id.unwrap());
        assert_eq!(
            snapshot.column_page(&prefix, &prefix, 100).unwrap().count(),
            0
        );
    }
    assert_eq!(ReadView::borrow_snapshot(&snapshot).unwrap().read_seq, 0);
    drop(encoded);
    drop(catalog);
    drop(snapshot);
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_logical_and_native_savepoint_lifecycle() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!("savepoints-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    let mut a = engine.session();
    let mut b = engine.session();
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut a, "START TRANSACTION READ ONLY");
    sql(&mut a, "SAVEPOINT s1");
    sql(&mut a, "SAVEPOINT s2");
    sql(&mut a, "RELEASE SAVEPOINT s1");
    assert_eq!(
        a.execute("ROLLBACK TO SAVEPOINT s2", &[], false)
            .unwrap_err()
            .code,
        1305
    );
    sql(&mut a, "COMMIT");
    sql(&mut a, "BEGIN");
    sql(&mut a, "SAVEPOINT before_read");
    sql(&mut b, "INSERT INTO t VALUES (7, 70)");
    assert!(sql(&mut a, "SELECT id FROM t").rows.is_empty());
    sql(&mut a, "ROLLBACK TO SAVEPOINT before_read");
    sql(&mut a, "COMMIT");
    sql(&mut b, "DELETE FROM t WHERE id=7");
    sql(&mut a, "BEGIN");
    sql(&mut a, "SAVEPOINT s1");
    sql(&mut a, "INSERT INTO t VALUES (1, 10)");
    sql(&mut a, "ROLLBACK TO SAVEPOINT s1");
    sql(&mut a, "COMMIT");
    assert!(sql(&mut b, "SELECT id FROM t").rows.is_empty());
    sql(&mut a, "BEGIN");
    sql(&mut a, "INSERT INTO t VALUES (2, 20)");
    for _ in 0..2000 {
        sql(&mut a, "SAVEPOINT s");
        sql(&mut a, "RELEASE SAVEPOINT s");
    }
    sql(&mut a, "SAVEPOINT earlier");
    for _ in 0..2000 {
        sql(&mut a, "SAVEPOINT repeated");
    }
    sql(&mut a, "SAVEPOINT later");
    sql(&mut a, "SAVEPOINT repeated");
    assert_eq!(
        a.execute("ROLLBACK TO SAVEPOINT later", &[], false)
            .unwrap_err()
            .code,
        1305
    );
    sql(&mut a, "ROLLBACK TO SAVEPOINT earlier");
    sql(&mut a, "SAVEPOINT s1");
    sql(&mut a, "SAVEPOINT s2");
    sql(&mut a, "RELEASE SAVEPOINT s1");
    assert_eq!(
        a.execute("ROLLBACK TO SAVEPOINT s2", &[], false)
            .unwrap_err()
            .code,
        1305
    );
    sql(&mut a, "COMMIT");
    assert_eq!(
        sql(&mut b, "SELECT id FROM t").rows,
        vec![vec![Cell::Int(2)]]
    );
    drop(a);
    drop(b);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_unknown_commit_stops_and_identifies_transaction() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!("unknown-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    let mut s = engine.session();
    sql(&mut s, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut s, "BEGIN");
    sql(&mut s, "INSERT INTO t VALUES (1, 10)");
    crate::rocks::FAIL_SQL_AFTER_NATIVE_COMMIT.with(|armed| armed.set(true));
    let error = s.execute("COMMIT", &[], false).unwrap_err();
    assert!(error.fatal);
    assert!(error.message.contains("txn_id="));
    assert!(engine.stopped.load(Ordering::Acquire));
    assert!(s.execute("SELECT * FROM t", &[], false).is_err());
    drop(s);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    let mut s = engine.session();
    assert_eq!(
        sql(&mut s, "SELECT v FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(10)]]
    );
    drop(s);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_scan_budget_does_not_stop_engine_or_force_point_write_scan() {
    use crate::storage::column_format::overlay_key;
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!("budget-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    let engine = Engine::open(&path).unwrap();
    let mut s = engine.session();
    sql(&mut s, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut s, "INSERT INTO t VALUES (1, 10)");
    let snapshot = engine.db.begin_read().unwrap();
    let catalog = snapshot.open_table(CATALOG).unwrap();
    let encoded = catalog.get("default.t").unwrap().unwrap();
    let schema: crate::types::Schema = serde_json::from_slice(encoded.value()).unwrap();
    let id = schema.id.unwrap();
    drop(encoded);
    drop(catalog);
    drop(snapshot);
    assert!(
        crate::storage::column_layout::try_auto_seal_table(
            &engine.db,
            0,
            id,
            &schema.primary,
            1,
            65536,
            crate::storage::column_layout::SealBudget {
                max_rows: 100,
                max_bytes: 65536,
                max_blocks: 10,
            },
        )
        .unwrap()
        .is_some()
    );
    let tx = engine.db.begin_write().unwrap();
    // Hot positions are now paged. Coverage is still collected as a bounded
    // input, so exercise its limit instead of relying on corrupt positions
    // without row heads to overflow the former all-at-once hot scan.
    for offset in 0..100_001 {
        tx.column_put(overlay_key(0, id, 1, offset, 1), 1_u64.to_be_bytes())
            .unwrap();
    }
    tx.commit().unwrap();
    // Exceeding the coverage budget must not stop the engine or block point
    // UPDATE/DELETE, which do not need a full scan.
    let error = s.execute("SELECT * FROM t", &[], false).unwrap_err();
    assert_eq!(error.code, 1037);
    assert!(!error.fatal);
    assert!(!engine.stopped.load(Ordering::Acquire));
    sql(&mut s, "UPDATE t SET v=11 WHERE id=1");
    assert_eq!(
        sql(&mut s, "SELECT v FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(11)]]
    );
    sql(&mut s, "DELETE FROM t WHERE id=1");
    assert!(sql(&mut s, "SELECT v FROM t WHERE id=1").rows.is_empty());
    drop(s);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_read_prepared_metadata_and_lifecycle() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!("sql-entries-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    let mut s = engine.session();
    sql(&mut s, "CREATE DATABASE d");
    sql(&mut s, "CREATE TABLE d.t(id INT PRIMARY KEY, v INT)");
    sql(&mut s, "CREATE TABLE d.other(id INT PRIMARY KEY, v INT)");
    sql(&mut s, "PREPARE p FROM 'INSERT INTO d.t VALUES (?, ?)'");
    sql(&mut s, "SET @id=1, @v=10");
    sql(&mut s, "EXECUTE p USING @id, @v");
    sql(&mut s, "INSERT INTO d.t VALUES (2,20),(3,20)");
    sql(&mut s, "INSERT INTO d.other VALUES (1,90)");
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM d.t").rows,
        vec![vec![Cell::Int(3)]]
    );
    assert_eq!(
        sql(&mut s, "SELECT SUM(v), MIN(v), MAX(v) FROM d.t").rows,
        vec![vec![Cell::Int(50), Cell::Int(10), Cell::Int(20)]]
    );
    assert_eq!(
        sql(&mut s, "SELECT AVG(v) FROM d.t WHERE v=20").rows,
        vec![vec![Cell::Float(20.0)]]
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT v,COUNT(*) FROM d.t GROUP BY v HAVING COUNT(*) > 1"
        )
        .rows,
        vec![vec![Cell::Int(20), Cell::Int(2)]]
    );
    assert_eq!(
        sql(&mut s, "SELECT a.id FROM d.t a JOIN d.other b ON a.id=b.id").rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT a.id FROM d.t a JOIN d.t b ON a.id=b.id WHERE a.id=1"
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT a.id FROM d.t a JOIN d.other b ON a.id=b.id JOIN d.t c ON b.id=c.id"
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
    for statement in [
        "DESCRIBE d.t",
        "EXPLAIN d.t",
        "SHOW CREATE TABLE d.t",
        "SHOW INDEX FROM d.t",
    ] {
        sql(&mut s, statement);
    }
    sql(&mut s, "PREPARE u FROM 'UPDATE d.t SET v=? WHERE id=?'");
    sql(&mut s, "SET @v=11, @id=1");
    sql(&mut s, "EXECUTE u USING @v,@id");
    sql(&mut s, "PREPARE x FROM 'DELETE FROM d.t WHERE id=?'");
    sql(&mut s, "SET @id=2");
    sql(&mut s, "EXECUTE x USING @id");
    let mut snapshot = engine.session();
    sql(&mut snapshot, "BEGIN");
    assert_eq!(
        sql(&mut snapshot, "SELECT v FROM d.t WHERE id=1").rows,
        vec![vec![Cell::Int(11)]]
    );
    sql(&mut s, "TRUNCATE TABLE d.t");
    assert!(sql(&mut s, "SELECT id FROM d.t").rows.is_empty());
    assert_eq!(
        sql(&mut snapshot, "SELECT v FROM d.t WHERE id=1").rows,
        vec![vec![Cell::Int(11)]]
    );
    sql(&mut snapshot, "COMMIT");
    drop(snapshot);
    sql(&mut s, "INSERT INTO d.t VALUES (1,77)");
    drop(s);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    let mut s = engine.session();
    assert_eq!(
        sql(&mut s, "SELECT v FROM d.t WHERE id=1").rows,
        vec![vec![Cell::Int(77)]]
    );
    assert_eq!(
        sql(&mut s, "SELECT v FROM d.other WHERE id=1").rows,
        vec![vec![Cell::Int(90)]]
    );
    sql(&mut s, "DROP TABLE d.t");
    sql(&mut s, "CREATE TABLE d.t(id INT PRIMARY KEY, v INT)");
    assert!(sql(&mut s, "SELECT id FROM d.t").rows.is_empty());
    sql(&mut s, "DROP DATABASE d");
    drop(s);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    let mut s = engine.session();
    assert!(s.execute("SELECT * FROM d.t", &[], false).is_err());
    drop(s);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_explain_select() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!("explain-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    let mut s = engine.session();
    sql(&mut s, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    let table = s.execute("EXPLAIN TABLE t", &[], false);
    let query = s.execute("EXPLAIN SELECT * FROM t", &[], false);
    assert!(
        table.is_ok() && query.is_ok(),
        "table={table:?}, query={query:?}"
    );
    let reply = query.unwrap();
    assert!(
        reply.rows.iter().flatten().any(
            |cell| matches!(cell, Cell::Text(text) if text.contains("Table Scan on default.t"))
        )
    );
    assert_eq!(sql(&mut s, "EXPLAIN TABLE `default`.`t`").rows.len(), 2);
    assert!(s.execute("EXPLAIN TABLE SELECT 1", &[], false).is_err());
    assert!(s.execute("EXPLAIN TABLE t extra", &[], false).is_err());
    assert!(
        s.execute("EXPLAIN SELECT missing FROM t", &[], false)
            .is_err()
    );
    let prepared = s.execute("EXPLAIN SELECT ? FROM t", &[], true).unwrap();
    assert_eq!(prepared.parameters, 1);
    drop(s);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_explicit_transaction_survives_process_kill() {
    use crate::storage::column_format::{KeyKind, table_prefix};
    const PATH_ENV: &str = "MORS_COLUMN_SQL_TXN_KILL_PATH";
    const MODE_ENV: &str = "MORS_COLUMN_SQL_TXN_KILL_MODE";
    if let Some(path) = std::env::var_os(PATH_ENV) {
        let path = std::path::PathBuf::from(path);
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        sql(
            &mut session,
            "CREATE TABLE t(id INT PRIMARY KEY, v INT, UNIQUE KEY ix_v(v))",
        );
        sql(&mut session, "BEGIN");
        sql(&mut session, "INSERT INTO t VALUES(1,10),(2,20)");
        sql(&mut session, "SAVEPOINT s");
        sql(
            &mut session,
            "INSERT INTO t VALUES(3,30),(4,40),(5,50),(6,60),(7,70),(8,80),(9,90),(10,100)",
        );
        let Some(Transaction::Write(tx)) = session.transaction.as_ref() else {
            panic!("missing SQL write transaction");
        };
        assert!(tx.sql_private_fragment_count_for_test() >= 2);
        sql(&mut session, "ROLLBACK TO SAVEPOINT s");
        sql(&mut session, "COMMIT");
        assert_eq!(std::env::var(MODE_ENV).unwrap(), "after");
        std::fs::write(path.join("ready"), b"committed").unwrap();
        loop {
            std::thread::park();
        }
    }
    for mode in ["before", "after"] {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/sql-test-dbs")
            .join(format!(
                "txn-kill-{mode}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .arg("--exact")
            .arg("engine::column_txn_tests::part3_tests::column_sql_explicit_transaction_survives_process_kill")
            .env(PATH_ENV, &path)
            .env(MODE_ENV, mode)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        if mode == "before" {
            command.env("MORS_TEST_COLUMN_SQL_BEFORE_PUBLISH", path.join("ready"));
        }
        let mut child = command.spawn().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !path.join("ready").exists() {
            assert!(
                child.try_wait().unwrap().is_none(),
                "SQL child exited before {mode} checkpoint"
            );
            if std::time::Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("SQL child did not reach {mode} checkpoint");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        child.kill().unwrap();
        assert!(!child.wait().unwrap().success());
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        let expected = if mode == "after" {
            vec![
                vec![Cell::Int(1), Cell::Int(10)],
                vec![Cell::Int(2), Cell::Int(20)],
            ]
        } else {
            vec![]
        };
        assert_eq!(
            sql(&mut session, "SELECT id,v FROM t ORDER BY id").rows,
            expected
        );
        assert_eq!(
            sql(&mut session, "SELECT v FROM t WHERE id=2").rows,
            if mode == "after" {
                vec![vec![Cell::Int(20)]]
            } else {
                vec![]
            }
        );
        assert_eq!(
            sql(&mut session, "SELECT COUNT(*) FROM t WHERE v=20").rows,
            vec![vec![Cell::Int(if mode == "after" { 1 } else { 0 })]]
        );
        let snapshot = engine.db.begin_read().unwrap();
        let private_count = snapshot.column_page(&[1, 8], &[1, 8], 100).unwrap().count();
        assert_eq!(private_count, 0);
        let entries = snapshot
            .open_table(crate::storage::SECONDARY_ENTRIES)
            .unwrap();
        assert_eq!(
            entries
                .range("default.t/ix_v/".."default.t/ix_v/\x7f")
                .unwrap()
                .count(),
            if mode == "after" { 2 } else { 0 }
        );
        drop(entries);
        let catalog = snapshot.open_table(CATALOG).unwrap();
        let encoded = catalog.get("default.t").unwrap().unwrap();
        let schema: crate::types::Schema = serde_json::from_slice(encoded.value()).unwrap();
        for kind in [KeyKind::Row, KeyKind::Index] {
            let prefix = table_prefix(kind, 0, schema.id.unwrap());
            assert_eq!(
                snapshot.column_page(&prefix, &prefix, 100).unwrap().count(),
                if mode == "after" { 2 } else { 0 }
            );
        }
        assert_eq!(
            ReadView::borrow_snapshot(&snapshot).unwrap().read_seq,
            if mode == "after" { 1 } else { 0 }
        );
        drop(encoded);
        drop(catalog);
        drop(snapshot);
        sql(&mut session, "INSERT INTO t VALUES(42,420)");
        assert_eq!(
            sql(&mut session, "SELECT v FROM t WHERE id=42").rows,
            vec![vec![Cell::Int(420)]]
        );
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }
}

#[test]
fn column_sql_committed_rows_survive_process_kill() {
    const ENV: &str = "MORS_COLUMN_SQL_KILL_TEST_PATH";
    if let Some(path) = std::env::var_os(ENV) {
        let path = std::path::PathBuf::from(path);
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
        sql(&mut session, "INSERT INTO t VALUES(1,10),(2,20)");
        std::fs::write(path.join("ready"), b"committed").unwrap();
        loop {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!(
            "kill-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg(
            "engine::column_txn_tests::part3_tests::column_sql_committed_rows_survive_process_kill",
        )
        .env(ENV, &path)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !path.join("ready").exists() {
        assert!(
            child.try_wait().unwrap().is_none(),
            "SQL child exited before commit"
        );
        if std::time::Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("SQL child did not commit in time");
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    child.kill().unwrap();
    assert!(!child.wait().unwrap().success());
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    assert_eq!(
        sql(&mut session, "SELECT id,v FROM t ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(10)],
            vec![Cell::Int(2), Cell::Int(20)]
        ]
    );
    assert_eq!(
        sql(&mut session, "SELECT v FROM t WHERE id=2").rows,
        vec![vec![Cell::Int(20)]]
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_keeps_existing_row_tables_working() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/sql-test-dbs")
        .join(format!(
            "mixed-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE old_t(id INT PRIMARY KEY, v INT)",
    );
    sql(&mut session, "INSERT INTO old_t VALUES(1,10)");
    sql(
        &mut session,
        "CREATE TABLE child_t(id INT PRIMARY KEY, pid INT, CONSTRAINT fk FOREIGN KEY(pid) REFERENCES old_t(id) ON DELETE CASCADE)",
    );
    sql(&mut session, "INSERT INTO child_t VALUES(1,1)");
    sql(
        &mut session,
        "CREATE TABLE new_t(id INT PRIMARY KEY, v INT)",
    );
    sql(&mut session, "INSERT INTO new_t VALUES(2,20)");
    sql(&mut session, "UPDATE old_t SET v=11 WHERE id=1");
    sql(&mut session, "INSERT INTO old_t VALUES(3,30)");
    assert!(
        session
            .execute("INSERT INTO child_t VALUES(2,99)", &[], false)
            .is_err()
    );
    assert_eq!(
        sql(&mut session, "SELECT id,v FROM old_t ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(11)],
            vec![Cell::Int(3), Cell::Int(30)]
        ]
    );
    assert_eq!(
        sql(&mut session, "SELECT id,v FROM new_t").rows,
        vec![vec![Cell::Int(2), Cell::Int(20)]]
    );
    sql(&mut session, "DELETE FROM old_t WHERE id=1");
    assert!(sql(&mut session, "SELECT id FROM child_t").rows.is_empty());
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_marker_rejects_damaged_layout() {
    let path = std::env::temp_dir().join(format!(
        "mors-column-sql-marker-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = Engine::open(&path).unwrap();
    // A damaged marker makes the maintenance scan stop the engine. This test
    // checks SQL rejection, so the background scan must not be running.
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    sql(&mut session, "CREATE DATABASE column_guard");
    sql(
        &mut session,
        "CREATE TABLE column_guard.t(id INT PRIMARY KEY, v INT)",
    );
    sql(&mut session, "CREATE TABLE other(id INT PRIMARY KEY)");
    sql(&mut session, "INSERT INTO column_guard.t VALUES(1,10)");
    sql(&mut session, "INSERT INTO other VALUES(2)");
    assert_eq!(
        sql(&mut session, "SELECT * FROM column_guard.t").rows,
        vec![vec![Cell::Int(1), Cell::Int(10)]]
    );
    let snapshot = engine.db.begin_read().unwrap();
    let id = View::Read(&snapshot, 0, None)
        .schema("column_guard.t")
        .unwrap()
        .id
        .unwrap();
    drop(snapshot);

    // The SQL row lives in the column layout. A damaged marker fails closed.
    let key = crate::storage::column_catalog::layout_key(0, id);
    let tx = engine.db.begin_write().unwrap();
    tx.column_put(&key, [2]).unwrap();
    tx.commit().unwrap();
    let error = session
        .execute("SELECT * FROM column_guard.t", &[], false)
        .unwrap_err();
    assert!(
        error
            .message
            .contains("unknown or damaged table layout marker"),
        "{error:?}"
    );
    assert_eq!(sql(&mut session, "SELECT * FROM other").rows.len(), 1);
    let tx = engine.db.begin_write().unwrap();
    tx.column_put(&key, [1]).unwrap();
    tx.commit().unwrap();
    drop(session);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    assert_eq!(
        sql(&mut session, "SELECT * FROM column_guard.t").rows,
        vec![vec![Cell::Int(1), Cell::Int(10)]]
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_metadata_initialization_follows_sql_writer_commit_and_rollback() {
    let path = std::env::temp_dir().join(format!(
        "mors-column-sql-init-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut session, "BEGIN");
    sql(&mut session, "INSERT INTO t VALUES(1,10)");
    let Some(Transaction::Write(tx)) = &session.transaction else {
        panic!("SQL did not retain its writer");
    };
    Publisher::initialize_in(tx).unwrap();
    Publisher::initialize_in(tx).unwrap();
    let before = engine.db.begin_read().unwrap();
    assert!(ReadView::borrow_snapshot(&before).is_ok());
    sql(&mut session, "ROLLBACK");
    let after = engine.db.begin_read().unwrap();
    assert!(ReadView::borrow_snapshot(&after).is_ok());
    assert!(sql(&mut session, "SELECT * FROM t").rows.is_empty());

    sql(&mut session, "BEGIN");
    sql(&mut session, "INSERT INTO t VALUES(2,20)");
    let Some(Transaction::Write(tx)) = &session.transaction else {
        panic!("SQL did not retain its writer");
    };
    Publisher::initialize_in(tx).unwrap();
    sql(&mut session, "COMMIT");
    let committed = engine.db.begin_read().unwrap();
    assert_eq!(ReadView::borrow_snapshot(&committed).unwrap().read_seq, 1);
    assert_eq!(
        sql(&mut session, "SELECT * FROM t").rows,
        vec![vec![Cell::Int(2), Cell::Int(20)]]
    );
    drop(committed);
    drop(after);
    drop(before);
    drop(session);
    drop(engine);

    let engine = Engine::open(&path).unwrap();
    let snapshot = engine.db.begin_read().unwrap();
    assert_eq!(ReadView::borrow_snapshot(&snapshot).unwrap().read_seq, 1);
    let mut session = engine.session();
    assert_eq!(
        sql(&mut session, "SELECT * FROM t").rows,
        vec![vec![Cell::Int(2), Cell::Int(20)]]
    );
    drop(session);
    drop(snapshot);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_view_borrows_the_snapshot_selected_by_sql_isolation() {
    let path = std::env::temp_dir().join(format!(
        "mors-column-sql-read-view-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    {
        let engine = Engine::open(&path).unwrap();
        let publisher = Publisher::open(&engine.db).unwrap();
        let mut repeatable = engine.session();
        let mut committed = engine.session();
        committed.isolation = TransactionIsolation::ReadCommitted;
        sql(&mut repeatable, "BEGIN");
        sql(&mut committed, "BEGIN");

        let select_view = |session: &Session| {
            session
                .with_view(|view| {
                    let View::Read(snapshot, _, _) = view else {
                        panic!("expected a SQL read snapshot");
                    };
                    let column = ReadView::borrow_snapshot(snapshot).map_err(storage)?;
                    assert!(std::ptr::eq(column.snapshot(), snapshot));
                    Ok((column.read_seq, column.catalog_root))
                })
                .unwrap()
        };
        assert_eq!(select_view(&repeatable), (0, 0));
        assert_eq!(select_view(&committed), (0, 0));
        assert!(matches!(
            publisher.publish(1, None, Some(7), |_, _| Ok(())),
            CommitOutcome::Committed(1)
        ));

        sql(&mut repeatable, "SELECT 1");
        sql(&mut committed, "SELECT 1");
        assert_eq!(select_view(&repeatable), (0, 0));
        assert_eq!(select_view(&committed), (1, 7));
        sql(&mut repeatable, "COMMIT");
        assert_eq!(select_view(&repeatable), (1, 7));
    }
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn sql_writer_handoff_preserves_locks_snapshot_and_pitr() {
    let path = std::env::temp_dir().join(format!(
        "mors-column-sql-owner-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = Engine::open_with_isolation(&path, TransactionIsolation::ReadCommitted).unwrap();
    let publisher = Publisher::open(&engine.db).unwrap();
    let mut writer = engine.session();
    let mut reader = engine.session();
    sql(&mut writer, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut writer, "INSERT INTO t VALUES(1,10)");
    sql(&mut writer, "CREATE PITR p FOR TABLE default t RANGE 1 'h'");
    sql(&mut writer, "UPDATE t SET v=11 WHERE id=1");
    let before = ReadView::from_snapshot(engine.db.begin_read().unwrap()).unwrap();
    let before_history = before.snapshot().history_time().unwrap().unwrap();
    let table_id = serde_json::from_slice::<crate::types::Schema>(
        before
            .snapshot()
            .open_table(CATALOG)
            .unwrap()
            .get("default.t")
            .unwrap()
            .unwrap()
            .value(),
    )
    .unwrap()
    .id
    .unwrap();
    sql(&mut writer, "BEGIN");
    writer.promote_staged_exclusive().unwrap();
    sql(&mut writer, "UPDATE t SET v=20 WHERE id=1");
    assert_eq!(
        sql(&mut writer, "SELECT v FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(20)]]
    );
    assert_eq!(
        sql(&mut reader, "SELECT v FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(11)]]
    );
    sql(&mut reader, "SET lock_wait_timeout=1");
    assert_eq!(
        reader
            .execute("UPDATE t SET v=30 WHERE id=1", &[], false)
            .unwrap_err()
            .code,
        1205
    );

    let Some(Transaction::Write(tx)) = writer.transaction.take() else {
        panic!("SQL writer did not retain its native transaction")
    };
    tx.begin_statement().unwrap();
    tx.column_put([1, 9, 98, 2], b"rolled back").unwrap();
    tx.end_statement(true).unwrap();
    assert!(tx.column_get([1, 9, 98, 2]).unwrap().is_none());
    tx.begin_statement().unwrap();
    tx.column_put([1, 9, 98, 3], b"own write").unwrap();
    tx.end_statement(false).unwrap();
    assert_eq!(tx.column_get([1, 9, 98, 3]).unwrap().unwrap(), b"own write");
    assert!(
        engine
            .db
            .begin_read()
            .unwrap()
            .column_get([1, 9, 98, 3])
            .unwrap()
            .is_none()
    );
    // The caller still owns both the SQL permit and logical lock here.
    assert!(writer.permit.is_some());
    assert!(writer.logical.is_some());
    let outcome = Publisher::publish_in(*tx, 123, None, Some(7), |tx, seq| {
        // CREATE and INSERT already took two sequences. This handoff publishes
        // the in-transaction column update with the third.
        apply_sql_column_rows(tx, seq)?;
        assert_eq!(seq, 3);
        assert_eq!(
            reader
                .execute("UPDATE t SET v=30 WHERE id=1", &[], false)
                .unwrap_err()
                .code,
            1205
        );
        tx.column_put([1, 9, 98, 1], b"committed")?;
        Ok(())
    });
    assert!(matches!(outcome, CommitOutcome::Committed(3)));
    assert!(writer.permit.is_some());
    assert!(writer.logical.is_some());
    writer.permit.take();
    writer.logical.take();
    assert_eq!(publisher.resolve(123).unwrap(), Some(3));
    // CREATE and INSERT already published two column sequences. The explicit
    // transaction's UPDATE is the third, observed inside publish_in above.
    assert_eq!((before.read_seq, before.catalog_root), (2, 0));
    assert!(
        before
            .snapshot()
            .column_get([1, 9, 98, 1])
            .unwrap()
            .is_none()
    );
    let after = publisher.read_view().unwrap();
    assert_eq!((after.read_seq, after.catalog_root), (3, 7));
    assert!(after.snapshot().history_time().unwrap().unwrap() > before_history);
    let historical = after
        .snapshot()
        .history_row_at(
            "default.t",
            table_id,
            &crate::storage::row_key("default.t", 1),
            before_history,
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Vec<Cell>>(&historical).unwrap(),
        vec![Cell::Int(1), Cell::Int(11)]
    );
    assert_eq!(
        after.snapshot().column_get([1, 9, 98, 1]).unwrap().unwrap(),
        b"committed"
    );
    assert_eq!(
        sql(&mut reader, "SELECT v FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(20)]]
    );
    sql(&mut reader, "UPDATE t SET v=30 WHERE id=1");
    sql(&mut writer, "BEGIN");
    writer.promote_staged_exclusive().unwrap();
    sql(&mut writer, "UPDATE t SET v=40 WHERE id=1");
    let Some(Transaction::Write(tx)) = writer.transaction.take() else {
        panic!("SQL writer did not retain its native transaction")
    };
    let outcome = Publisher::publish_in(*tx, 124, None, None, |tx, seq| {
        // Stage the in-transaction UPDATE into this publication, then reject
        // the batch so the staged row is discarded with it.
        apply_sql_column_rows(tx, seq)?;
        tx.column_put([1, 9, 98, 4], b"rejected")?;
        Err(std::io::Error::other("injected publication rejection"))
    });
    assert!(matches!(outcome, CommitOutcome::Rejected(_)));
    writer.permit.take();
    writer.logical.take();
    assert_eq!(publisher.resolve(124).unwrap(), None);
    assert_eq!(
        sql(&mut reader, "SELECT v FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(30)]]
    );
    assert!(
        publisher
            .read_view()
            .unwrap()
            .snapshot()
            .column_get([1, 9, 98, 4])
            .unwrap()
            .is_none()
    );
    drop(before);
    drop(after);
    drop(writer);
    drop(reader);
    drop(engine);
    let engine = Engine::open_with_isolation(&path, TransactionIsolation::ReadCommitted).unwrap();
    let publisher = Publisher::open(&engine.db).unwrap();
    assert_eq!(publisher.resolve(123).unwrap(), Some(3));
    let mut reader = engine.session();
    assert_eq!(
        sql(&mut reader, "SELECT v FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(30)]]
    );
    drop(reader);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn session_writer_stages_private_fragments_under_both_leases() {
    use crate::column_buffer::{Mutation, PrivateWrites, StagedRow};
    use crate::object_ids::{ColumnIdKind, reserve_column_ids, reserve_column_ids_in};
    use crate::storage::column_format::private_key;
    use std::mem::size_of;

    for (isolation, shared) in [
        (TransactionIsolation::Snapshot, false),
        (TransactionIsolation::ReadCommitted, true),
    ] {
        let path = std::env::temp_dir().join(format!(
            "mors-column-session-stage-{}-{}-{shared}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let engine = Engine::open_with_isolation(&path, isolation).unwrap();
        let publisher = Publisher::open(&engine.db).unwrap();
        if shared {
            reserve_column_ids(&engine.db, ColumnIdKind::Row, 1).unwrap();
        }
        let mut writer = engine.session();
        sql(&mut writer, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
        sql(&mut writer, "INSERT INTO t VALUES(1,10)");
        let before = publisher.read_view().unwrap();
        // This fixture exercises native shared and exclusive leases directly.
        writer.isolation = TransactionIsolation::Snapshot;
        sql(&mut writer, "BEGIN");
        writer.isolation = isolation;
        sql(&mut writer, "UPDATE t SET v=20 WHERE id=1");
        assert_eq!(writer.permit.as_ref().unwrap().shared, shared);
        let Some(Transaction::Write(tx)) = writer.transaction.take() else {
            panic!("missing session writer")
        };
        let owner = *reserve_column_ids_in(&tx, ColumnIdKind::Transaction, 1)
            .unwrap()
            .start();
        let generation = *reserve_column_ids_in(&tx, ColumnIdKind::Generation, 1)
            .unwrap()
            .start();
        let make = || {
            PrivateWrites::new(
                1,
                2,
                owner,
                generation,
                false,
                4,
                4 * size_of::<StagedRow>() + 128,
                4,
                512,
            )
            .unwrap()
        };
        let mutation = |value: &'static [u8]| Mutation {
            row_id: 1,
            sort_key: Box::from(&b""[..]),
            value: Some(Box::from(value)),
        };
        let mut writes = make();
        writes.push_with_expected(mutation(b"first"), None).unwrap();
        let savepoint = writes.savepoint();
        tx.begin_statement().unwrap();
        tx.column_put([1, 9, 98, 98], b"rolled back").unwrap();
        writes
            .push_with_expected(mutation(b"discarded"), None)
            .unwrap();
        writes.stage_in(&tx).unwrap();
        let mut retry = make();
        retry.push_with_expected(mutation(b"first"), None).unwrap();
        retry
            .push_with_expected(mutation(b"discarded"), None)
            .unwrap();
        retry.stage_in(&tx).unwrap();
        assert_eq!(writes.fragments(), retry.fragments());
        let mut conflict = make();
        conflict
            .push_with_expected(mutation(b"different"), None)
            .unwrap();
        assert!(
            conflict
                .stage_in(&tx)
                .unwrap_err()
                .to_string()
                .contains("identity reused")
        );
        tx.end_statement(true).unwrap();
        writes.rollback(savepoint).unwrap();
        assert!(tx.column_get([1, 9, 98, 98]).unwrap().is_none());
        writes.push_with_expected(mutation(b"last"), None).unwrap();
        writes.stage_in(&tx).unwrap();
        let private = private_key(1, 2, owner, generation, 0);
        assert!(before.snapshot().column_get(&private).unwrap().is_none());
        assert!(
            publisher
                .read_view()
                .unwrap()
                .snapshot()
                .column_get([1, 9, 98, 99])
                .unwrap()
                .is_none()
        );
        let staged_view = engine.db.begin_read().unwrap();
        let durable_through = staged_view
            .open_table(FORMAT)
            .unwrap()
            .get("column_last_transaction_id")
            .unwrap()
            .unwrap()
            .value();
        assert!(durable_through >= owner);
        let outcome = Publisher::publish_in(*tx, owner, None, None, |tx, _seq| {
            let mut rows = Vec::new();
            for reference in writes.fragments() {
                let bytes = staged_view
                    .column_get_bounded(reference.key(), reference.bytes)?
                    .ok_or_else(|| std::io::Error::other("missing private fragment"))?;
                crate::column_buffer::visit_fragment(&bytes, reference, |row| rows.push(row))?;
            }
            rows.extend(writes.buffer.rows.iter().cloned());
            rows.sort_unstable_by_key(|row| (row.mutation.row_id, row.sequence));
            rows.dedup_by(|later, first| {
                if later.mutation.row_id == first.mutation.row_id {
                    std::mem::swap(later, first);
                    true
                } else {
                    false
                }
            });
            for row in &rows {
                if let Some(value) = row.mutation.value.as_deref() {
                    tx.column_put([1, 9, 98, 99], value)?;
                }
            }
            Ok(())
        });
        assert!(matches!(outcome, CommitOutcome::Committed(_)));
        writer.permit.take();
        writer.logical.take();
        assert!(
            before
                .snapshot()
                .column_get([1, 9, 98, 99])
                .unwrap()
                .is_none()
        );
        assert_eq!(
            publisher
                .read_view()
                .unwrap()
                .snapshot()
                .column_get([1, 9, 98, 99])
                .unwrap(),
            Some(b"last".to_vec())
        );
        drop(staged_view);
        drop(before);
        drop(writer);
        drop(engine);
        let engine = Engine::open_with_isolation(&path, isolation).unwrap();
        assert!(
            engine
                .db
                .begin_read()
                .unwrap()
                .column_get(private)
                .unwrap()
                .is_some()
        );
        assert_eq!(
            engine
                .db
                .begin_read()
                .unwrap()
                .column_get([1, 9, 98, 99])
                .unwrap(),
            Some(b"last".to_vec())
        );
        // Reopen skips the unused part of the durable transaction ID window.
        let first_after_reopen = durable_through + 1;
        assert_eq!(
            reserve_column_ids(&engine.db, ColumnIdKind::Transaction, 1).unwrap(),
            first_after_reopen..=first_after_reopen
        );
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }
}

#[test]
fn staged_commit_relocates_after_seal_without_native_permit() {
    let path = std::env::temp_dir().join(format!(
        "mors-staged-seal-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    if let Some(maintenance) = &engine.column_maintenance {
        maintenance.stop_for_test();
    }
    let mut session = engine.session();
    sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut session, "INSERT INTO t VALUES(1,10),(2,20)");
    sql(&mut session, "BEGIN");
    sql(&mut session, "UPDATE t SET v=11 WHERE id=1");
    assert!(matches!(session.transaction, Some(Transaction::Staged(_))));
    assert!(session.permit.is_none());
    sql(&mut session, "SELECT id FROM t WHERE id=2 FOR UPDATE");
    assert!(session.permit.is_none());
    round12_seal_int_rows(&engine, &[1, 2]);
    sql(&mut session, "COMMIT");
    assert_eq!(
        sql(&mut session, "SELECT v FROM t ORDER BY id").rows,
        vec![vec![Cell::Int(11)], vec![Cell::Int(20)]]
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn staged_unknown_commit_stops_before_waiter_can_proceed() {
    let path = std::env::temp_dir().join(format!(
        "mors-staged-unknown-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let engine = Engine::open_with_isolation(&path, TransactionIsolation::ReadCommitted).unwrap();
    let mut writer = engine.session();
    sql(&mut writer, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut writer, "INSERT INTO t VALUES(1,10)");
    sql(&mut writer, "BEGIN");
    sql(&mut writer, "UPDATE t SET v=11 WHERE id=1");
    let other = engine.clone();
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let waiter = std::thread::spawn(move || {
        let mut session = other.session();
        sql(&mut session, "SET lock_wait_timeout=5");
        started_tx.send(()).unwrap();
        done_tx
            .send(session.execute("UPDATE t SET v=12 WHERE id=1", &[], false))
            .unwrap();
    });
    started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(matches!(
        done_rx.recv_timeout(Duration::from_millis(200)),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout)
    ));
    crate::rocks::FAIL_SQL_AFTER_NATIVE_COMMIT.with(|armed| armed.set(true));
    crate::rocks::TEST_UNKNOWN_RETAINED.with(|observed| observed.set(false));
    assert!(writer.execute("COMMIT", &[], false).unwrap_err().fatal);
    assert!(engine.stopped.load(Ordering::Acquire));
    assert!(crate::rocks::TEST_UNKNOWN_RETAINED.with(|observed| observed.get()));
    assert!(
        done_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .is_err()
    );
    waiter.join().unwrap();
    drop(writer);
    drop(engine);
    let engine = Engine::open_with_isolation(&path, TransactionIsolation::ReadCommitted).unwrap();
    let mut reader = engine.session();
    assert_eq!(
        sql(&mut reader, "SELECT v FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(11)]]
    );
    drop(reader);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_point_directory_get_for_text_and_prepared() {
    use crate::storage::{column_catalog, column_layout};
    let path = std::env::temp_dir().join(format!(
        "mors-point-directory-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, true).unwrap();
    engine.stop_column_maintenance_for_test();
    let scope = *crate::object_ids::reserve_column_ids(
        &engine.db,
        crate::object_ids::ColumnIdKind::Generation,
        1,
    )
    .unwrap()
    .start();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE t(id INT PRIMARY KEY, k INT, c CHAR(120), pad CHAR(60))",
    );
    for id in 1..=4 {
        sql(
            &mut session,
            &format!("INSERT INTO t VALUES ({id},{},'c','pad')", id * 10),
        );
        if id <= 3 {
            seal_int_rows_with_scope(&engine, "default.t", &[id], Some(scope));
        }
    }
    session
        .execute("SELECT k FROM t WHERE id = ?", &[], true)
        .unwrap();
    for (statement, params, expected) in [
        ("SELECT k FROM t WHERE id = 1", vec![], 10),
        ("SELECT k FROM t WHERE id = 3", vec![], 30),
        ("SELECT k FROM t WHERE id = ?", vec![Cell::Int(3)], 30),
    ] {
        column_catalog::BLOCK_READ_TRACE.with(|trace| trace.set((0, 0)));
        column_layout::POINT_COLUMN_TRACE.with(|trace| trace.borrow_mut().clear());
        crate::storage::COLUMN_BATCH_TRACE.with(|trace| *trace.borrow_mut() = None);
        assert_eq!(
            session.execute(statement, &params, false).unwrap().rows,
            vec![vec![Cell::Int(expected)]]
        );
        assert_eq!(
            column_catalog::BLOCK_READ_TRACE.with(|trace| trace.get()),
            (1, 0)
        );
        column_layout::POINT_COLUMN_TRACE.with(|trace| assert_eq!(&*trace.borrow(), &[0, 1, 2, 3]));
        crate::storage::COLUMN_BATCH_TRACE.with(|trace| assert!(trace.borrow().is_none()));
    }
    let snapshot = engine.db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let table = {
        let _access = view.column_access();
        view.schema("default.t").unwrap().id.unwrap()
    };
    let catalog = column_catalog::catalog_snapshot(&snapshot, 0, table).unwrap();
    let blocks = catalog.block_pages().next_page(4).unwrap();
    assert_eq!(blocks.len(), 3);
    let block_id = blocks.last().unwrap().block_id;
    drop(snapshot);
    for (count, indexed) in [(0, 0), (3, 3)] {
        let tx = engine.db.begin_write().unwrap();
        column_catalog::set_head_counts_for_test(&tx, 0, table, count, indexed).unwrap();
        tx.commit().unwrap();
        let snapshot = engine.db.begin_read().unwrap();
        let catalog = column_catalog::catalog_snapshot(&snapshot, 0, table).unwrap();
        assert_eq!(
            catalog.block_by_id(block_id).unwrap_err().kind(),
            std::io::ErrorKind::InvalidData
        );
        drop(snapshot);
    }
    let tx = engine.db.begin_write().unwrap();
    column_catalog::set_head_counts_for_test(&tx, 0, table, 3, 0).unwrap();
    tx.commit().unwrap();
    column_catalog::BLOCK_READ_TRACE.with(|trace| trace.set((0, 0)));
    assert_eq!(
        sql(&mut session, "SELECT k FROM t WHERE id=4").rows,
        vec![vec![Cell::Int(40)]]
    );
    assert!(
        sql(&mut session, "SELECT k FROM t WHERE id=99")
            .rows
            .is_empty()
    );
    assert_eq!(
        column_catalog::BLOCK_READ_TRACE.with(|trace| trace.get()),
        (0, 0)
    );
    sql(&mut session, "DELETE FROM t WHERE id=3");
    column_catalog::BLOCK_READ_TRACE.with(|trace| trace.set((0, 0)));
    assert!(
        sql(&mut session, "SELECT k FROM t WHERE id=3")
            .rows
            .is_empty()
    );
    assert_eq!(
        column_catalog::BLOCK_READ_TRACE.with(|trace| trace.get()),
        (0, 0)
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_sql_point_directory_rejects_empty_head() {
    use crate::storage::column_catalog;
    let path = std::env::temp_dir().join(format!(
        "mors-point-empty-directory-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, true).unwrap();
    engine.stop_column_maintenance_for_test();
    let scope = *crate::object_ids::reserve_column_ids(
        &engine.db,
        crate::object_ids::ColumnIdKind::Generation,
        1,
    )
    .unwrap()
    .start();
    let mut session = engine.session();
    sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY, k INT)");
    for id in 1..=3 {
        sql(
            &mut session,
            &format!("INSERT INTO t VALUES ({id},{})", id * 10),
        );
        seal_int_rows_with_scope(&engine, "default.t", &[id], Some(scope));
    }
    assert_eq!(
        sql(&mut session, "SELECT k FROM t WHERE id = 3").rows,
        vec![vec![Cell::Int(30)]]
    );
    let snapshot = engine.db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let table = {
        let _access = view.column_access();
        view.schema("default.t").unwrap().id.unwrap()
    };
    let catalog = column_catalog::catalog_snapshot(&snapshot, 0, table).unwrap();
    assert_eq!(catalog.block_count, 3);
    let block_id = catalog
        .block_pages()
        .next_page(4)
        .unwrap()
        .last()
        .unwrap()
        .block_id;
    drop(snapshot);
    let tx = engine.db.begin_write().unwrap();
    column_catalog::set_head_counts_for_test(&tx, 0, table, 0, 0).unwrap();
    tx.commit().unwrap();
    let snapshot = engine.db.begin_read().unwrap();
    assert_eq!(
        column_catalog::catalog_snapshot(&snapshot, 0, table)
            .unwrap()
            .block_by_id(block_id)
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::InvalidData
    );
    drop(snapshot);
    let error = session
        .execute("SELECT k FROM t WHERE id = 3", &[], false)
        .unwrap_err();
    assert_eq!(error.code, 1105);
    assert!(
        error.message.contains("block reference in empty directory"),
        "{error:?}"
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_round12_autoincrement_recovery_and_load() {
    let path = std::env::temp_dir().join(format!(
        "mors-r12-auto-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE t(id BIGINT PRIMARY KEY AUTO_INCREMENT, v VARCHAR(32))",
    );
    sql(&mut session, "INSERT INTO t(v) VALUES('a'),('b')");
    sql(
        &mut session,
        "INSERT INTO t VALUES(10,'ten'),(NULL,'eleven'),(0,'twelve')",
    );
    assert_eq!(
        sql(&mut session, "SELECT id FROM t ORDER BY id").rows,
        vec![
            vec![Cell::Int(1)],
            vec![Cell::Int(2)],
            vec![Cell::Int(10)],
            vec![Cell::Int(11)],
            vec![Cell::Int(12)]
        ]
    );
    assert_eq!(
        session
            .execute("INSERT INTO t VALUES(10,'duplicate')", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    sql(&mut session, "BEGIN");
    sql(&mut session, "SAVEPOINT s");
    sql(&mut session, "INSERT INTO t(v) VALUES('rolled')");
    sql(&mut session, "ROLLBACK TO SAVEPOINT s");
    sql(&mut session, "COMMIT");
    round12_seal_int_rows(&engine, &[1, 2]);
    sql(&mut session, "INSERT INTO t(v) VALUES('after seal')");
    sql(&mut session, "BEGIN");
    session
        .execute_local(
            "LOAD DATA LOCAL INFILE 'synthetic.csv' INTO TABLE t FIELDS TERMINATED BY ','",
            Box::new(std::io::Cursor::new(b"0,load\n")),
        )
        .unwrap();
    sql(&mut session, "COMMIT");
    sql(&mut session, "BEGIN");
    sql(&mut session, "INSERT INTO t(v) VALUES('rollback')");
    sql(&mut session, "ROLLBACK");
    drop(session);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    sql(&mut session, "INSERT INTO t(v) VALUES('reopened')");
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(8)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT COUNT(*) FROM t WHERE v='rolled' OR v='rollback'"
        )
        .rows,
        vec![vec![Cell::Int(0)]]
    );
    sql(
        &mut session,
        "CREATE TABLE u(id INT UNSIGNED AUTO_INCREMENT, k VARCHAR(8), PRIMARY KEY(id,k))",
    );
    sql(&mut session, "INSERT INTO u(k) VALUES('x'),('y')");
    sql(&mut session, "TRUNCATE TABLE u");
    sql(&mut session, "INSERT INTO u(k) VALUES('x'),('y')");
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM u WHERE id=1").rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM u").rows,
        vec![vec![Cell::Int(2)]]
    );
    sql(
        &mut session,
        "CREATE TABLE exhaustion(id BIGINT UNSIGNED PRIMARY KEY AUTO_INCREMENT)",
    );
    sql(
        &mut session,
        "INSERT INTO exhaustion VALUES(18446744073709551615)",
    );
    assert_eq!(
        session
            .execute("INSERT INTO exhaustion VALUES(NULL)", &[], false)
            .unwrap_err()
            .code,
        1690
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_round12_pk_update_cold_spill_and_ddl_guards() {
    let path = std::env::temp_dir().join(format!(
        "mors-r12-pk-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut s = engine.session();
    sql(&mut s, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(
        &mut s,
        "INSERT INTO t VALUES(1,10),(2,20),(3,30),(4,40),(5,50),(6,60)",
    );
    round12_seal_int_rows(&engine, &[1, 2, 3]);
    let fk_statement = "ALTER TABLE t ADD CONSTRAINT fk FOREIGN KEY (v) REFERENCES t(id)";
    let fk_error = s.execute(fk_statement, &[], false).unwrap_err();
    assert_eq!(fk_error.code, 1452, "{fk_statement}: {fk_error:?}");
    sql(&mut s, "BEGIN");
    sql(&mut s, "ALTER TABLE t ADD COLUMN z INT");
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM t WHERE z IS NULL").rows,
        vec![vec![Cell::Int(6)]]
    );
    sql(&mut s, "ROLLBACK");
    assert!(s.execute("SELECT z FROM t", &[], false).is_err());
    sql(&mut s, "BEGIN");
    sql(&mut s, "ALTER TABLE t RENAME COLUMN v TO z");
    assert_eq!(
        sql(&mut s, "SELECT z FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(10)]]
    );
    assert!(s.execute("SELECT v FROM t", &[], false).is_err());
    sql(&mut s, "ROLLBACK");
    assert_eq!(
        sql(&mut s, "SELECT v FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(10)]]
    );
    sql(&mut s, "UPDATE t SET id=id+1");
    sql(&mut s, "UPDATE t SET id=9-id WHERE id=2 OR id=7");
    sql(&mut s, "UPDATE t SET id=9-id WHERE id=2 OR id=7");
    assert!(sql(&mut s, "SELECT v FROM t WHERE id=1").rows.is_empty());
    assert_eq!(
        sql(&mut s, "SELECT v FROM t WHERE id=2").rows,
        vec![vec![Cell::Int(10)]]
    );
    assert_eq!(
        s.execute("UPDATE t SET id=7 WHERE id=2", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*),SUM(v) FROM t").rows,
        vec![vec![Cell::Int(6), Cell::Int(210)]]
    );
    sql(&mut s, "BEGIN");
    sql(&mut s, "UPDATE t SET id=20 WHERE id=2");
    assert_eq!(
        s.execute("UPDATE t SET id=7 WHERE id=20", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(
        sql(&mut s, "SELECT v FROM t WHERE id=20").rows,
        vec![vec![Cell::Int(10)]]
    );
    sql(&mut s, "SAVEPOINT s");
    sql(&mut s, "UPDATE t SET id=id+100");
    let Some(Transaction::Write(tx)) = s.transaction.as_ref() else {
        panic!("missing transaction")
    };
    assert!(tx.sql_private_fragment_count_for_test() >= 2);
    sql(&mut s, "ROLLBACK TO SAVEPOINT s");
    assert_eq!(
        sql(&mut s, "SELECT v FROM t WHERE id=20").rows,
        vec![vec![Cell::Int(10)]]
    );
    sql(&mut s, "UPDATE t SET id=21 WHERE id=20");
    sql(&mut s, "ROLLBACK");
    sql(
        &mut s,
        "CREATE TABLE c(a VARCHAR(10), b INT, v INT, PRIMARY KEY(a,b))",
    );
    sql(&mut s, "INSERT INTO c VALUES('x',1,10),('x',2,20)");
    sql(&mut s, "UPDATE c SET b=b+1");
    assert_eq!(
        sql(&mut s, "SELECT v FROM c WHERE a='x' AND b=2").rows,
        vec![vec![Cell::Int(10)]]
    );
    drop(s);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    let mut s = engine.session();
    assert!(sql(&mut s, "SELECT v FROM t WHERE id=1").rows.is_empty());
    assert_eq!(
        sql(&mut s, "SELECT v FROM t WHERE id=2").rows,
        vec![vec![Cell::Int(10)]]
    );
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*),SUM(v) FROM t").rows,
        vec![vec![Cell::Int(6), Cell::Int(210)]]
    );
    assert!(
        sql(&mut s, "SELECT v FROM c WHERE a='x' AND b=1")
            .rows
            .is_empty()
    );
    assert_eq!(
        sql(&mut s, "SELECT v FROM c WHERE a='x' AND b=2").rows,
        vec![vec![Cell::Int(10)]]
    );
    sql(&mut s, "DROP TABLE t");
    drop(s);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn round13_secondary_indexes_transactions_and_backfill() {
    let path = std::env::temp_dir().join(format!(
        "mors-r13-index-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut s = engine.session();
    sql(
        &mut s,
        "CREATE TABLE t(id INT PRIMARY KEY, v INT, u INT, INDEX idx_v(v), UNIQUE KEY uq_u(u))",
    );
    sql(
        &mut s,
        "INSERT INTO t VALUES (1,10,1),(2,20,2),(3,30,NULL),(4,40,NULL),(5,50,5)",
    );
    round12_seal_int_rows(&engine, &[1, 2]);
    assert_eq!(
        s.execute("INSERT INTO t VALUES (6,60,1)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(
        s.execute("UPDATE t SET u=1 WHERE id=2", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    sql(&mut s, "BEGIN");
    sql(&mut s, "SAVEPOINT a");
    sql(&mut s, "UPDATE t SET id=11, v=99 WHERE id=1");
    sql(
        &mut s,
        "INSERT INTO t VALUES (6,60,6),(7,70,7),(8,80,8),(9,90,9),(10,100,10)",
    );
    let Some(Transaction::Write(tx)) = s.transaction.as_ref() else {
        panic!("missing writer")
    };
    assert!(tx.sql_private_fragment_count_for_test() >= 1);
    sql(&mut s, "ROLLBACK TO SAVEPOINT a");
    assert_eq!(
        sql(&mut s, "SELECT v FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(10)]]
    );
    sql(&mut s, "COMMIT");
    sql(&mut s, "BEGIN");
    sql(
        &mut s,
        "INSERT INTO t VALUES (6,60,6),(7,70,7),(8,80,8),(9,90,9),(10,100,10)",
    );
    sql(&mut s, "CREATE UNIQUE INDEX private_idx ON t(v)");
    assert_eq!(
        s.execute("INSERT INTO t VALUES (11,60,11)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    sql(&mut s, "ROLLBACK");
    sql(&mut s, "CREATE UNIQUE INDEX uq_v ON t(v)");
    assert_eq!(
        s.execute("INSERT INTO t VALUES (6,10,6)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    sql(&mut s, "DROP INDEX uq_v ON t");
    sql(&mut s, "UPDATE t SET id=11, v=99 WHERE id=1");
    sql(&mut s, "DELETE FROM t WHERE id=2");
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM t WHERE v=99").rows,
        vec![vec![Cell::Int(1)]]
    );
    sql(&mut s, "TRUNCATE TABLE t");
    sql(&mut s, "INSERT INTO t VALUES (1,10,1)");
    drop(s);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    let mut s = engine.session();
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(1)]]
    );
    drop(s);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn round13_sysbench_index_lifecycle_and_snapshot() {
    let path = std::env::temp_dir().join(format!(
        "mors-r13-sb-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut s = engine.session();
    let mut rr = engine.session();
    let mut rc = engine.session();
    sql(
        &mut s,
        "CREATE TABLE sbtest(id INT PRIMARY KEY AUTO_INCREMENT, k INT NOT NULL, c VARCHAR(120) NOT NULL, pad VARCHAR(60) NOT NULL, INDEX k_1(k))",
    );
    sql(
        &mut s,
        "INSERT INTO sbtest(k,c,pad) VALUES (10,'a','p'),(20,'b','p'),(10,'c','p'),(30,'d','p'),(40,'e','p'),(50,'f','p')",
    );
    seal_int_rows(&engine, "default.sbtest", &[1, 2, 3]);
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM sbtest WHERE k=10").rows,
        vec![vec![Cell::Int(2)]]
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT COUNT(*) FROM sbtest a JOIN sbtest b ON a.id=b.id WHERE a.k=10"
        )
        .rows,
        vec![vec![Cell::Int(2)]]
    );
    sql(&mut rr, "BEGIN");
    assert_eq!(
        sql(&mut rr, "SELECT COUNT(*) FROM sbtest WHERE k=10").rows,
        vec![vec![Cell::Int(2)]]
    );
    sql(
        &mut rc,
        "SET SESSION transaction_isolation = 'READ-COMMITTED'",
    );
    sql(&mut rc, "BEGIN");
    sql(&mut s, "BEGIN");
    sql(&mut s, "UPDATE sbtest SET k=99 WHERE k=10");
    sql(&mut s, "UPDATE sbtest SET id=11 WHERE id=1");
    sql(&mut s, "SAVEPOINT a");
    sql(&mut s, "DELETE FROM sbtest WHERE k=99");
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM sbtest WHERE k=99").rows,
        vec![vec![Cell::Int(0)]]
    );
    sql(&mut s, "ROLLBACK TO SAVEPOINT a");
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM sbtest WHERE k=99").rows,
        vec![vec![Cell::Int(2)]]
    );
    sql(&mut s, "COMMIT");
    assert_eq!(
        sql(&mut rr, "SELECT COUNT(*) FROM sbtest WHERE k=10").rows,
        vec![vec![Cell::Int(2)]]
    );
    assert_eq!(
        sql(&mut rc, "SELECT COUNT(*) FROM sbtest WHERE k=99").rows,
        vec![vec![Cell::Int(2)]]
    );
    sql(&mut rr, "COMMIT");
    sql(&mut rc, "COMMIT");
    sql(&mut s, "BEGIN");
    sql(&mut s, "DELETE FROM sbtest WHERE k=99");
    sql(&mut s, "ROLLBACK");
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM sbtest WHERE k=99").rows,
        vec![vec![Cell::Int(2)]]
    );
    sql(&mut rr, "BEGIN");
    assert_eq!(
        sql(&mut rr, "SELECT COUNT(*) FROM sbtest WHERE k=99").rows,
        vec![vec![Cell::Int(2)]]
    );
    sql(&mut s, "TRUNCATE TABLE sbtest");
    sql(&mut s, "INSERT INTO sbtest(k,c,pad) VALUES (10,'z','p')");
    assert_eq!(
        sql(&mut rr, "SELECT COUNT(*) FROM sbtest WHERE k=99").rows,
        vec![vec![Cell::Int(2)]]
    );
    sql(&mut rr, "COMMIT");
    assert_eq!(
        sql(&mut s, "SELECT id FROM sbtest WHERE k=10").rows,
        vec![vec![Cell::Int(1)]]
    );
    drop(rr);
    drop(rc);
    drop(s);
    drop(engine);
    let engine = Engine::open(&path).unwrap();
    let mut s = engine.session();
    assert_eq!(
        sql(&mut s, "SELECT id FROM sbtest WHERE k=10").rows,
        vec![vec![Cell::Int(1)]]
    );
    drop(s);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn round13_unique_backfill_drop_and_physical_cleanup() {
    use crate::kv::TableDefinition;
    let path = std::env::temp_dir().join(format!(
        "mors-r13-ddl-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut s = engine.session();
    sql(&mut s, "CREATE DATABASE d");
    sql(
        &mut s,
        "CREATE TABLE t(id INT PRIMARY KEY, a INT, b INT, UNIQUE KEY ab(a,b))",
    );
    sql(
        &mut s,
        "INSERT INTO t VALUES(1,1,1),(2,2,1),(3,NULL,1),(4,NULL,1),(5,1,2)",
    );
    round12_seal_int_rows(&engine, &[1, 2]);
    assert_eq!(
        s.execute("INSERT INTO t VALUES(6,1,1)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(
        s.execute("CREATE UNIQUE INDEX bad ON t(b)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    sql(&mut s, "CREATE INDEX ix_b ON t(b)");
    sql(&mut s, "DROP INDEX ix_b ON t");
    sql(
        &mut s,
        "CREATE TABLE d.u(id INT PRIMARY KEY, v INT, INDEX ix(v))",
    );
    sql(&mut s, "INSERT INTO d.u VALUES(1,1)");
    sql(&mut s, "DROP DATABASE d");
    sql(&mut s, "DROP TABLE t");
    let snap = engine.db.begin_read().unwrap();
    let indexes = snap
        .open_table(TableDefinition::<&str, u8>::new("secondary_indexes_v1"))
        .unwrap();
    assert_eq!(
        indexes.range("default.t/".."default.t0").unwrap().count(),
        0
    );
    assert_eq!(indexes.range("d.".."d/").unwrap().count(), 0);
    drop(indexes);
    drop(snap);
    drop(s);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn round13_prefix_load_and_statement_rollback() {
    use crate::kv::TableDefinition;
    let path = std::env::temp_dir().join(format!(
        "mors-r13-load-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut s = engine.session();
    sql(
        &mut s,
        "CREATE TABLE t(id INT PRIMARY KEY, v INT, u VARCHAR(20), INDEX ix_v(v), UNIQUE KEY uq_u(u(3)))",
    );
    sql(&mut s, "INSERT INTO t VALUES(1,1,'abcd'),(2,2,'defg')");
    assert_eq!(
        s.execute("INSERT INTO t VALUES(3,3,'abcz')", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    sql(&mut s, "BEGIN");
    let load = "LOAD DATA LOCAL INFILE 'synthetic.csv' INTO TABLE t FIELDS TERMINATED BY ','";
    let failed = s.execute_local(
        load,
        Box::new(std::io::Cursor::new(
            b"3,3,ghi\n4,4,jkl\n5,5,mno\n6,6,pqr\n7,7,stu\n8,8,abcZ\n",
        )),
    );
    assert_eq!(failed.unwrap_err().code, 1062);
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM t WHERE v=3").rows,
        vec![vec![Cell::Int(0)]]
    );
    s.execute_local(
        load,
        Box::new(std::io::Cursor::new(
            b"3,3,ghi\n4,4,jkl\n5,5,mno\n6,6,pqr\n7,7,stu\n",
        )),
    )
    .unwrap();
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM t WHERE v=7").rows,
        vec![vec![Cell::Int(1)]]
    );
    sql(&mut s, "SAVEPOINT a");
    assert_eq!(
        s.execute("UPDATE t SET id=2 WHERE v=7", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(
        sql(&mut s, "SELECT id FROM t WHERE v=7").rows,
        vec![vec![Cell::Int(7)]]
    );
    sql(&mut s, "ROLLBACK TO SAVEPOINT a");
    sql(&mut s, "COMMIT");
    let snap = engine.db.begin_read().unwrap();
    assert_eq!(
        snap.open_table(TableDefinition::<&str, u8>::new("secondary_indexes_v1"))
            .unwrap()
            .range("default.t/ix_v/".."default.t/ix_v/\x7f")
            .unwrap()
            .count(),
        7
    );
    drop(snap);
    drop(s);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_round14_sql_pruning_and_error_semantics() {
    let path = std::env::temp_dir().join(format!(
        "mors-r14-prune-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE t(id INT PRIMARY KEY, d DATE, k INT, v INT, s VARCHAR(20), n INT, x DECIMAL(10,2))",
    );
    sql(
        &mut session,
        "INSERT INTO t VALUES (1,'2024-01-01',10,1,'alpha',NULL,-10.50),(2,'2024-02-01',10,2,'zulu',NULL,-2.10),(3,'2025-06-01',20,3,'target',7,1.00),(4,'2025-07-01',30,4,'target',8,1.00),(5,'2025-08-01',80,5,'zzzz',9,2.00),(6,'2025-09-01',90,6,'zzzz',10,3.00)",
    );
    let generation = *crate::object_ids::reserve_column_ids(
        &engine.db,
        crate::object_ids::ColumnIdKind::Generation,
        1,
    )
    .unwrap()
    .start();
    let blocks = [[1, 2], [3, 4], [5, 6]].map(|ids| {
        round14_seal(
            &engine,
            "default.t",
            &ids.map(|id| vec![Cell::Int(id)]),
            generation,
        )
    });
    sql(&mut session, "SELECT id,s FROM t");
    let (all, baseline) = round14_trace();
    assert_eq!(all, blocks);
    let rows = sql(
        &mut session,
        "SELECT id,s FROM t WHERE d >= '2025-01-01' AND d < '2026-01-01' AND k < 50",
    )
    .rows;
    assert_eq!(
        rows,
        vec![
            vec![Cell::Int(3), Cell::Text("target".into())],
            vec![Cell::Int(4), Cell::Text("target".into())]
        ]
    );
    let (selected, bytes) = round14_trace();
    assert_eq!(selected, vec![blocks[1]]);
    assert!(bytes < baseline);
    assert_eq!(
        sql(&mut session, "SELECT id FROM t WHERE d = DATE '2025-06-01'").rows,
        vec![vec![Cell::Int(3)]]
    );
    assert_eq!(round14_trace().0, vec![blocks[1]]);
    assert_eq!(
        sql(
            &mut session,
            "SELECT SUM(v) FROM t WHERE d BETWEEN '2025-01-01' AND '2025-12-31' AND k < 50"
        )
        .rows,
        vec![vec![Cell::Int(7)]]
    );
    assert_eq!(round14_trace().0, vec![blocks[1]]);
    assert_eq!(
        sql(&mut session, "SELECT id FROM t WHERE s='middle'").rows,
        Vec::<Vec<Cell>>::new()
    );
    assert!(
        round14_trace().0.is_empty(),
        "Bloom must reject a gap within alpha..zulu"
    );
    assert_eq!(
        sql(&mut session, "SELECT id FROM t WHERE n IS NULL")
            .rows
            .len(),
        2
    );
    assert_eq!(round14_trace().0, vec![blocks[0]]);
    assert_eq!(
        sql(&mut session, "SELECT id FROM t WHERE n IS NOT NULL")
            .rows
            .len(),
        4
    );
    assert_eq!(round14_trace().0, vec![blocks[1], blocks[2]]);
    assert_eq!(
        sql(&mut session, "SELECT id FROM t WHERE x = 1.0")
            .rows
            .len(),
        2
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT id FROM t WHERE x >= -2.1 AND x <= 1.00"
        )
        .rows
        .len(),
        3
    );
    sql(
        &mut session,
        "UPDATE t SET d='2025-05-01', k=10, n=1 WHERE id=1",
    );
    sql(&mut session, "UPDATE t SET n=NULL WHERE id=3");
    assert_eq!(
        sql(
            &mut session,
            "SELECT SUM(v) FROM t WHERE d >= '2025-01-01' AND d < '2026-01-01' AND k < 50"
        )
        .rows,
        vec![vec![Cell::Int(8)]]
    );
    assert_eq!(round14_trace().0, vec![blocks[1]]);
    assert_eq!(
        sql(&mut session, "SELECT id FROM t WHERE n IS NULL")
            .rows
            .len(),
        2
    );
    sql(&mut session, "BEGIN");
    sql(
        &mut session,
        "INSERT INTO t VALUES (7,'2025-10-01',25,7,'target',NULL,1.00)",
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT SUM(v) FROM t WHERE k >= 20 AND k < 50"
        )
        .rows,
        vec![vec![Cell::Int(14)]]
    );
    assert_eq!(round14_trace().0, vec![blocks[1]]);
    assert_eq!(
        sql(
            &mut session,
            "SELECT SUM(v) FROM t WHERE d >= '2025-01-01' AND d < '2026-01-01' AND k < 50"
        )
        .rows,
        vec![vec![Cell::Int(15)]]
    );
    assert_eq!(round14_trace().0, vec![blocks[1]]);
    sql(&mut session, "UPDATE t SET k=1 WHERE id=5");
    assert_eq!(
        sql(
            &mut session,
            "SELECT SUM(v) FROM t WHERE d >= '2025-01-01' AND d < '2026-01-01' AND k < 50"
        )
        .rows,
        vec![vec![Cell::Int(20)]]
    );
    sql(&mut session, "ROLLBACK");
    // Use an operation that always errors in this engine, independently of sql_mode.
    assert!(
        session
            .execute("SELECT id FROM t WHERE d='bad' AND k=999", &[], false)
            .is_err()
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn column_round14_composite_prefix_prunes_blocks_and_keeps_hot_rows() {
    let path = std::env::temp_dir().join(format!(
        "mors-r14-prefix-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE t(a VARCHAR(20), b INT, v INT, PRIMARY KEY(a,b))",
    );
    sql(
        &mut session,
        "INSERT INTO t VALUES ('a',1,10),('m',1,20),('z',1,30)",
    );
    let generation = *crate::object_ids::reserve_column_ids(
        &engine.db,
        crate::object_ids::ColumnIdKind::Generation,
        1,
    )
    .unwrap()
    .start();
    let blocks = ["a", "m", "z"].map(|a| {
        round14_seal(
            &engine,
            "default.t",
            &[vec![Cell::Text(a.into()), Cell::Int(1)]],
            generation,
        )
    });
    assert_eq!(
        sql(&mut session, "SELECT b,v FROM t WHERE a='m'").rows,
        vec![vec![Cell::Int(1), Cell::Int(20)]]
    );
    assert_eq!(round14_trace().0, vec![blocks[1]]);
    sql(&mut session, "UPDATE t SET v=21 WHERE a='m' AND b=1");
    sql(&mut session, "INSERT INTO t VALUES ('m',2,22)");
    assert_eq!(
        sql(&mut session, "SELECT b,v FROM t WHERE a='m'")
            .rows
            .len(),
        2
    );
    assert_eq!(round14_trace().0, vec![blocks[1]]);
    sql(&mut session, "BEGIN");
    sql(&mut session, "INSERT INTO t VALUES ('m',3,23)");
    assert_eq!(
        sql(&mut session, "SELECT b,v FROM t WHERE a='m'")
            .rows
            .len(),
        3
    );
    assert_eq!(round14_trace().0, vec![blocks[1]]);
    sql(&mut session, "ROLLBACK");
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn bound_comparison_preserves_text_key_candidates() {
    let path = std::env::temp_dir().join(format!("mors-text-key-domain-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    for statement in [
        "CREATE TABLE pk (k VARCHAR(12) PRIMARY KEY)",
        "CREATE TABLE scan (k VARCHAR(12))",
        "CREATE TABLE lookup (id INT PRIMARY KEY,k VARCHAR(12),INDEX ix(k))",
        "INSERT INTO pk VALUES ('1'),('01'),('2')",
        "INSERT INTO scan VALUES ('1'),('01'),('2')",
        "INSERT INTO lookup VALUES (1,'1'),(2,'01'),(3,'2')",
    ] {
        sql(&mut session, statement);
    }

    for (source, primary, secondary) in [
        ("pk", true, false),
        ("scan", false, false),
        ("lookup", false, true),
        ("(SELECT k FROM pk) AS derived", false, false),
    ] {
        let query = format!("SELECT k FROM {source} WHERE k=? ORDER BY k");
        session.execute(&query, &[], true).unwrap();
        sql(&mut session, &format!("PREPARE compare_key FROM '{query}'"));
        for (literal, param, expected, textual) in [
            ("1", Cell::Int(1), vec!["01", "1"], false),
            ("'1'", Cell::Text("1".into()), vec!["1"], true),
        ] {
            let expected: Vec<_> = expected
                .into_iter()
                .map(|s| vec![Cell::Text(s.into())])
                .collect();
            sql(&mut session, &format!("SET @key_arg={literal}"));
            for entry in ["plain", "binary", "sql"] {
                crate::query::PRIMARY_PREFIX_LOOKUPS.set(0);
                crate::exec_guard::reset_stats();
                let reply = match entry {
                    "plain" => sql(&mut session, &query.replace('?', literal)),
                    "binary" => session
                        .execute_prepared(&query, std::slice::from_ref(&param))
                        .unwrap(),
                    _ => sql(&mut session, "EXECUTE compare_key USING @key_arg"),
                };
                assert_eq!(reply.rows, expected, "{query} {entry} {literal}");
                if source.starts_with('(') {
                    continue;
                }
                assert_eq!(
                    crate::query::PRIMARY_PREFIX_LOOKUPS.get(),
                    usize::from(textual && primary),
                    "{query} {entry} {literal}"
                );
                assert_eq!(
                    crate::exec_guard::snapshot_stats().secondary_index_lookups,
                    usize::from(textual && secondary),
                    "{query} {entry} {literal}"
                );
            }
        }
        sql(&mut session, "DEALLOCATE PREPARE compare_key");
    }

    for (expression, expected, uses_secondary) in [
        ("CAST('1' AS CHAR(1))", vec!["1"], true),
        ("CAST(1 AS SIGNED)", vec!["01", "1"], false),
        ("1 + 0", vec!["01", "1"], false),
    ] {
        crate::exec_guard::reset_stats();
        let reply = sql(
            &mut session,
            &format!("SELECT k FROM lookup WHERE k={expression} ORDER BY k"),
        );
        let expected = expected
            .into_iter()
            .map(|value| vec![Cell::Text(value.into())])
            .collect::<Vec<_>>();
        assert_eq!(reply.rows, expected, "{expression}");
        assert_eq!(
            crate::exec_guard::snapshot_stats().secondary_index_lookups,
            usize::from(uses_secondary),
            "{expression}"
        );
    }
    drop((session, engine));
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn bound_integer_key_accepts_only_exact_integral_numeric_literals() {
    let path = std::env::temp_dir().join(format!("mors-integer-key-domain-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    for statement in [
        "CREATE TABLE ints (id INT PRIMARY KEY, v INT)",
        "INSERT INTO ints VALUES (1,10),(2,20)",
        "CREATE TABLE texts (k VARCHAR(12) PRIMARY KEY)",
        "INSERT INTO texts VALUES ('1'),('01')",
    ] {
        sql(&mut session, statement);
    }

    for (literal, expected_lookup, expected_rows) in
        [("1.0", 1, 1), ("1.5", 0, 0), ("1.0000000000000001", 0, 0)]
    {
        crate::query::PRIMARY_PREFIX_LOOKUPS.set(0);
        let reply = sql(
            &mut session,
            &format!("SELECT id FROM ints WHERE id={literal}"),
        );
        assert_eq!(reply.rows.len(), expected_rows, "{literal}");
        assert_eq!(
            crate::query::PRIMARY_PREFIX_LOOKUPS.get(),
            expected_lookup,
            "{literal}"
        );
    }
    crate::query::PRIMARY_PREFIX_LOOKUPS.set(0);
    assert_eq!(
        sql(&mut session, "SELECT k FROM texts WHERE k=1")
            .rows
            .len(),
        2
    );
    assert_eq!(crate::query::PRIMARY_PREFIX_LOOKUPS.get(), 0);
    drop((session, engine));
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn bound_join_implicit_text_conversion_skips_unmatched_bad_rows() {
    let path = std::env::temp_dir().join(format!("mors-implicit-domain-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    for statement in [
        "CREATE TABLE ta (id INT PRIMARY KEY,k VARCHAR(12))",
        "CREATE TABLE tb (k INT)",
        "INSERT INTO ta VALUES (0,'bad'),(1,'1')",
        "INSERT INTO tb VALUES (1),(1),(1)",
    ] {
        sql(&mut session, statement);
    }
    for predicate in ["WHERE a.k=1", "WHERE 1=a.k", "AND a.k=1", "AND 1=a.k"] {
        let reply = sql(
            &mut session,
            &format!("SELECT a.id FROM ta a JOIN tb b ON a.id=b.k {predicate} ORDER BY a.id"),
        );
        assert_eq!(reply.rows, vec![vec![Cell::Int(1)]; 3], "{predicate}");
    }
    drop((session, engine));
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn bound_join_predicates_keep_candidate_and_output_evaluation_domains() {
    let path = std::env::temp_dir().join(format!("mors-join-domain-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    for statement in [
        "CREATE TABLE a (id INT PRIMARY KEY,payload INT,num VARCHAR(12))",
        "CREATE TABLE b (id INT PRIMARY KEY,k INT,num VARCHAR(12))",
        "INSERT INTO a VALUES (1,3,'1'),(2,4,'bad'),(3,5,'1')",
        "INSERT INTO b VALUES (1,1,'1'),(2,1,'1'),(3,4,'bad')",
    ] {
        sql(&mut session, statement);
    }
    let matched = vec![
        vec![Cell::Int(1), Cell::Int(1)],
        vec![Cell::Int(1), Cell::Int(2)],
    ];
    let mut extended = matched.clone();
    extended.extend([
        vec![Cell::Int(2), Cell::Null],
        vec![Cell::Int(3), Cell::Null],
    ]);
    for (tail, expected, sleep_calls) in [
        ("JOIN b ON a.id=b.k AND a.payload+SLEEP(0)>0", &matched, 2),
        ("JOIN b ON a.id=b.k WHERE a.payload+SLEEP(0)>0", &matched, 2),
        ("LEFT JOIN b ON a.id=b.k AND b.k+SLEEP(0)>0", &extended, 2),
        (
            "LEFT JOIN b ON a.id=b.k WHERE a.payload+SLEEP(0)>0",
            &extended,
            4,
        ),
        (
            "JOIN b ON a.id=b.k AND CAST(a.num AS SIGNED)=1",
            &matched,
            0,
        ),
        (
            "LEFT JOIN b ON a.id=b.k AND CAST(b.num AS SIGNED)=1",
            &extended,
            0,
        ),
        (
            "JOIN b ON a.id=b.k WHERE CAST(a.num AS SIGNED)=1",
            &matched,
            0,
        ),
        (
            "JOIN b ON a.id=b.k AND CASE WHEN b.id>0 THEN true ELSE CAST(a.num AS SIGNED)=1 END",
            &matched,
            0,
        ),
        ("JOIN b ON a.id=b.k AND b.id>0", &matched, 0),
    ] {
        let query = format!("SELECT a.id,b.id FROM a {tail} ORDER BY a.id,b.id");
        session.execute(&query, &[], true).unwrap();
        sql(&mut session, &format!("PREPARE join_check FROM '{query}'"));
        for entry in ["plain", "binary", "sql"] {
            crate::expr::TEST_SLEEP_CALLS.set(0);
            let reply = match entry {
                "plain" => sql(&mut session, &query),
                "binary" => session.execute_prepared(&query, &[]).unwrap(),
                _ => sql(&mut session, "EXECUTE join_check"),
            };
            assert_eq!(&reply.rows, expected, "{entry} {tail}");
            assert_eq!(
                crate::expr::TEST_SLEEP_CALLS.get(),
                sleep_calls,
                "{entry} {tail}"
            );
        }
        sql(&mut session, "DEALLOCATE PREPARE join_check");
    }

    sql(&mut session, "INSERT INTO b VALUES (4,1,'bad')");
    let query = "SELECT a.id FROM a LEFT JOIN b ON a.id=b.k AND CAST(b.num AS SIGNED)=1";
    session.execute(query, &[], true).unwrap();
    sql(&mut session, &format!("PREPARE bad_join FROM '{query}'"));
    for result in [
        session.execute(query, &[], false),
        session.execute_prepared(query, &[]),
        session.execute("EXECUTE bad_join", &[], false),
    ] {
        let error = result.unwrap_err();
        assert_eq!((error.code, error.state), (20203, "HY000"));
    }
    drop((session, engine));
    std::fs::remove_dir_all(path).unwrap();
}
