mod common;
#[path = "common/physical.rs"]
#[allow(dead_code)]
mod physical;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};
#[cfg(not(feature = "rocks-sql"))]
use redb::TableDefinition;

#[cfg(not(feature = "rocks-sql"))]
const CATALOG: TableDefinition<&str, &[u8]> = TableDefinition::new("catalog_v1");
#[cfg(not(feature = "rocks-sql"))]
const FORMAT: TableDefinition<&str, u64> = TableDefinition::new("format");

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
        #[cfg(feature = "rocks-sql")]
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
        #[cfg(not(feature = "rocks-sql"))]
        {
            let db = redb::Database::open(f.path.join("mors.redb")).unwrap();
            let tx = db.begin_write().unwrap();
            let mut schema: serde_json::Value = serde_json::from_slice(&original).unwrap();
            match corruption {
                "version" => {
                    tx.open_table(FORMAT)
                        .unwrap()
                        .insert("version", 58)
                        .unwrap();
                }
                "duplicate" => {
                    schema["fields"][2]["sequence_slot"] = 0.into();
                }
                "non-auto" => {
                    schema["fields"][0]["sequence_slot"] = 3.into();
                }
                "out-of-range" => {
                    schema["fields"][1]["sequence_slot"] = 64.into();
                }
                _ => unreachable!(),
            }
            let data = serde_json::to_vec(&schema).unwrap();
            tx.open_table(CATALOG)
                .unwrap()
                .insert("default.t", data.as_slice())
                .unwrap();
            tx.commit().unwrap();
            drop(db);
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
        #[cfg(feature = "rocks-sql")]
        {
            let db = physical::open(&f.path);
            db.put(physical::key("format", b"version"), 59u64.to_le_bytes())
                .unwrap();
            db.put(physical::key("catalog_v1", b"default.t"), &original)
                .unwrap();
        }
        #[cfg(not(feature = "rocks-sql"))]
        {
            let db = redb::Database::open(f.path.join("mors.redb")).unwrap();
            let tx = db.begin_write().unwrap();
            tx.open_table(FORMAT)
                .unwrap()
                .insert("version", 59)
                .unwrap();
            tx.open_table(CATALOG)
                .unwrap()
                .insert("default.t", original.as_slice())
                .unwrap();
            tx.commit().unwrap();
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
