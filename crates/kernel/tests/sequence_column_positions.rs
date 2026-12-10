mod common;
#[path = "common/physical.rs"]
#[allow(dead_code)]
mod physical;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};

#[test]
fn auto_increment_counters_follow_columns_through_add_rollback_restart_and_truncate() {
    let mut f = Fixture::new();
    let mut s = f.session();
    sql(
        &mut s,
        "CREATE TABLE t(a INT AUTO_INCREMENT, b INT AUTO_INCREMENT, v INT)",
    );
    sql(&mut s, "INSERT INTO t(a,b,v) VALUES(10,100,1)");
    sql(&mut s, "ALTER TABLE t ADD COLUMN x INT FIRST");
    sql(&mut s, "INSERT INTO t(v) VALUES(2)");
    sql(&mut s, "ALTER TABLE t ADD COLUMN y INT AFTER a");
    sql(&mut s, "INSERT INTO t(v) VALUES(3)");
    assert_eq!(
        sql(&mut s, "SELECT a,b FROM t ORDER BY a").rows,
        vec![
            vec![Cell::Int(10), Cell::Int(100)],
            vec![Cell::Int(11), Cell::Int(101)],
            vec![Cell::Int(12), Cell::Int(102)],
        ]
    );
    sql(&mut s, "BEGIN");
    sql(&mut s, "ALTER TABLE t ADD COLUMN z INT FIRST");
    sql(&mut s, "INSERT INTO t(v) VALUES(4)");
    sql(&mut s, "ROLLBACK");
    sql(&mut s, "INSERT INTO t(v) VALUES(5)");
    assert_eq!(
        sql(&mut s, "SELECT a,b FROM t WHERE v=5").rows,
        vec![vec![Cell::Int(14), Cell::Int(104)]]
    );
    drop(s);
    f.engine.take();
    f.engine = Some(Engine::open(&f.path).unwrap());
    let mut s = f.session();
    sql(&mut s, "INSERT INTO t(v) VALUES(6)");
    assert_eq!(
        sql(&mut s, "SELECT a,b FROM t WHERE v=6").rows,
        vec![vec![Cell::Int(15), Cell::Int(105)]]
    );
    sql(&mut s, "TRUNCATE TABLE t");
    sql(&mut s, "INSERT INTO t(v) VALUES(7)");
    assert_eq!(
        sql(&mut s, "SELECT a,b FROM t").rows,
        vec![vec![Cell::Int(1), Cell::Int(1)]]
    );
}

#[test]
fn column_auto_increment_survives_delete_rollback_restore_and_reopen() {
    use mors_kernel::engine::TransactionIsolation;

    let fixture = Fixture::new();
    let path = fixture.path.join("column-sequences");
    let open = |new| Engine::open_service(&path, TransactionIsolation::ReadCommitted, new).unwrap();
    let pair = |a, b| vec![Cell::Int(a), Cell::Int(b)];
    {
        let engine = open(true);
        let mut writer = engine.session();
        let mut reader = engine.session();
        sql(
            &mut writer,
            "CREATE TABLE t(a INT AUTO_INCREMENT, b BIGINT AUTO_INCREMENT, KEY by_b(b))",
        );
        sql(
            &mut writer,
            "INSERT INTO t VALUES(NULL,2),(3,NULL),(NULL,NULL)",
        );
        assert_eq!(
            sql(&mut reader, "SELECT a,b FROM t ORDER BY a").rows,
            vec![pair(1, 2), pair(3, 3), pair(4, 4)]
        );
        for statement in [
            "INSERT INTO t VALUES(100,2),(NULL,NULL),(NULL,NULL)",
            "DELETE FROM t WHERE a>=100",
            "ALTER TABLE t ADD COLUMN tag INT FIRST",
            "BEGIN",
            "INSERT INTO t(tag) VALUES(1)",
        ] {
            sql(&mut writer, statement);
        }
        assert_eq!(
            sql(&mut writer, "SELECT a,b FROM t WHERE tag=1").rows,
            vec![pair(103, 7)]
        );
        assert!(
            sql(&mut reader, "SELECT a,b FROM t WHERE tag=1")
                .rows
                .is_empty()
        );
        for statement in [
            "ROLLBACK",
            "UPDATE t SET b=200 WHERE a=1",
            "INSERT INTO t(tag) VALUES(2)",
            "CREATE SNAPSHOT saved_sequences FOR ACCOUNT sys",
            "INSERT INTO t(a,b) VALUES(500,5000)",
            "RESTORE TABLE default.t{snapshot='saved_sequences'}",
        ] {
            sql(&mut writer, statement);
        }
        assert_eq!(
            sql(&mut reader, "SELECT a,b FROM t WHERE b=200").rows,
            vec![pair(1, 200)]
        );
        assert_eq!(
            sql(&mut reader, "SELECT a,b FROM t WHERE tag=2").rows,
            vec![pair(104, 201)]
        );
        assert!(
            sql(&mut reader, "SELECT a,b FROM t WHERE b=5000")
                .rows
                .is_empty()
        );
    }
    let engine = open(false);
    let mut session = engine.session();
    sql(&mut session, "INSERT INTO t(tag) VALUES(3)");
    assert_eq!(
        sql(&mut session, "SELECT a,b FROM t WHERE tag=3").rows,
        vec![pair(105, 202)]
    );
    assert_eq!(sql(&mut session, "DELETE FROM t WHERE b=200").affected, 1);
    assert!(
        sql(&mut session, "SELECT a,b FROM t WHERE b=200")
            .rows
            .is_empty()
    );
    sql(&mut session, "TRUNCATE TABLE t");
    sql(&mut session, "INSERT INTO t(tag) VALUES(4)");
    assert_eq!(
        sql(&mut session, "SELECT a,b FROM t").rows,
        vec![pair(1, 1)]
    );
}

#[test]
fn column_non_primary_sequence_checks_unique_keys_after_allocation() {
    use mors_kernel::engine::TransactionIsolation;

    let fixture = Fixture::new();
    let engine = Engine::open_service(
        &fixture.path.join("unique-sequence"),
        TransactionIsolation::ReadCommitted,
        true,
    )
    .unwrap();
    let mut writer = engine.session();
    let mut reader = engine.session();
    sql(
        &mut writer,
        "CREATE TABLE t(id INT PRIMARY KEY AUTO_INCREMENT, b BIGINT AUTO_INCREMENT, UNIQUE KEY by_b(b))",
    );
    sql(
        &mut writer,
        "INSERT INTO t VALUES(20,NULL),(NULL,30),(NULL,NULL)",
    );
    let error = writer
        .execute("INSERT INTO t VALUES(23,31)", &[], false)
        .unwrap_err();
    assert_eq!(error.code, 1062);
    assert!(
        sql(&mut reader, "SELECT id FROM t WHERE id=23")
            .rows
            .is_empty()
    );
    sql(&mut writer, "INSERT INTO t VALUES(23,0)");
    assert_eq!(
        sql(&mut reader, "SELECT id,b FROM t ORDER BY id").rows,
        [(20, 1), (21, 30), (22, 31), (23, 32)]
            .into_iter()
            .map(|(id, b)| vec![Cell::Int(id), Cell::Int(b)])
            .collect::<Vec<_>>()
    );
    assert_eq!(
        sql(&mut reader, "SELECT id FROM t WHERE b=32").rows,
        vec![vec![Cell::Int(23)]]
    );
}

#[test]
fn slots_upgrade_only_when_needed_and_invalid_metadata_fails_closed() {
    let mut f = Fixture::new();
    let mut s = f.session();
    sql(
        &mut s,
        "CREATE TABLE t(a INT AUTO_INCREMENT, b INT AUTO_INCREMENT)",
    );
    sql(&mut s, "ALTER TABLE t ADD COLUMN after_b INT");
    sql(&mut s, "BEGIN");
    sql(&mut s, "ALTER TABLE t ADD COLUMN rolled_back INT FIRST");
    sql(&mut s, "ROLLBACK");
    drop(s);
    f.engine.take();
    assert_eq!(physical::format_version(&f.path), 67);
    f.engine = Some(Engine::open(&f.path).unwrap());
    let mut s = f.session();
    sql(&mut s, "ALTER TABLE t ADD COLUMN first_col INT FIRST");
    drop(s);
    f.engine.take();
    let original;
    {
        assert_eq!(physical::format_version(&f.path), 67);
        let mut schema = physical::catalog_schemas(&f.path)
            .remove("default.t")
            .unwrap();
        schema.as_object_mut().unwrap().remove("created_time");
        original = serde_json::to_vec(&schema).unwrap();
    }
    for corruption in ["version", "duplicate", "non-auto", "out-of-range"] {
        {
            let db = physical::open(&f.path);
            let mut schema: serde_json::Value = serde_json::from_slice(&original).unwrap();
            match corruption {
                "version" => db
                    .put(physical::key("format", b"version"), 58u64.to_le_bytes())
                    .unwrap(),
                "duplicate" => schema["fields"][2]["sequence_slot"] = 0.into(),
                "non-auto" => schema["fields"][0]["sequence_slot"] = 3.into(),
                "out-of-range" => schema["fields"][1]["sequence_slot"] = 64.into(),
                _ => unreachable!(),
            }
            db.put(
                physical::key("catalog_v1", b"default.t"),
                serde_json::to_vec(&schema).unwrap(),
            )
            .unwrap();
        }
        let error = match Engine::open(&f.path) {
            Ok(_) => panic!("accepted {corruption} sequence metadata"),
            Err(error) => error,
        };
        assert!(
            error
                .message
                .contains("invalid auto-increment counter slot"),
            "{error:?}"
        );
        {
            let db = physical::open(&f.path);
            db.put(physical::key("format", b"version"), 59u64.to_le_bytes())
                .unwrap();
            db.put(physical::key("catalog_v1", b"default.t"), &original)
                .unwrap();
        }
    }
    f.engine = Some(Engine::open(&f.path).unwrap());
}

#[test]
#[ignore = "requires MORS_OLD_BINARY pointing at the v58 reader"]
fn v58_reader_refuses_stable_sequence_slots() {
    let mut f = Fixture::new();
    let mut s = f.session();
    sql(&mut s, "CREATE TABLE t(id INT AUTO_INCREMENT)");
    sql(&mut s, "ALTER TABLE t ADD COLUMN x INT FIRST");
    drop(s);
    f.engine.take();
    let output = std::process::Command::new(std::env::var("MORS_OLD_BINARY").unwrap())
        .args([
            "serve",
            "--data",
            f.path.to_str().unwrap(),
            "--listen",
            "127.0.0.1:0",
            "--user",
            "fixture",
        ])
        .env("MORS_PASSWORD", "synthetic-test-only")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("unsupported storage format"));
}
