mod common;
#[cfg(feature = "rocks-sql")]
#[path = "common/physical.rs"]
#[allow(dead_code)]
mod physical;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};
#[cfg(not(feature = "rocks-sql"))]
use redb::{ReadableDatabase, ReadableTable, TableDefinition};

#[test]
fn drop_column_checks_indexes_before_mutation_and_rebuilds_them() {
    let mut f = Fixture::new();
    let mut s = f.session();
    sql(
        &mut s,
        "CREATE TABLE t(a INT,b INT,c INT,UNIQUE KEY u(a,b),KEY kc(c))",
    );
    sql(&mut s, "INSERT INTO t VALUES(1,1,10),(1,2,20)");
    sql(&mut s, "BEGIN");
    assert_eq!(
        s.execute("ALTER TABLE t DROP COLUMN b", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(
        sql(&mut s, "SELECT * FROM t ORDER BY b").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(1), Cell::Int(10)],
            vec![Cell::Int(1), Cell::Int(2), Cell::Int(20)]
        ]
    );
    sql(&mut s, "DELETE FROM t WHERE b=2");
    sql(&mut s, "ALTER TABLE t DROP COLUMN b");
    assert_eq!(
        s.execute("INSERT INTO t VALUES(1,30)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    sql(&mut s, "ROLLBACK");
    assert_eq!(sql(&mut s, "SELECT * FROM t ORDER BY b").rows.len(), 2);
    sql(&mut s, "DELETE FROM t WHERE b=2");
    sql(&mut s, "ALTER TABLE t DROP COLUMN b");
    sql(&mut s, "ALTER TABLE t RENAME COLUMN a TO z");
    assert_eq!(
        s.execute("INSERT INTO t VALUES(1,30)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    sql(&mut s, "ALTER TABLE t DROP COLUMN c");
    assert_eq!(
        s.execute("ALTER TABLE t DROP COLUMN z", &[], false)
            .unwrap_err()
            .code,
        1113
    );
    drop(s);
    f.engine.take();
    f.engine = Some(Engine::open(&f.path).unwrap());
    let mut s = f.session();
    assert_eq!(
        sql(&mut s, "SELECT z FROM t").rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        s.execute("INSERT INTO t VALUES(1)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    sql(&mut s, "INSERT INTO t VALUES(2)");
}

#[test]
fn reshape_preserves_views_sequences_and_transaction_rollback() {
    let mut f = Fixture::new();
    let mut s = f.session();
    sql(
        &mut s,
        "CREATE TABLE t(a INT,id INT AUTO_INCREMENT PRIMARY KEY,b INT)",
    );
    sql(&mut s, "INSERT INTO t(a,b) VALUES(10,20)");
    sql(&mut s, "CREATE VIEW v AS SELECT * FROM t");
    sql(&mut s, "CREATE VIEW v2 AS SELECT * FROM v");
    sql(&mut s, "CREATE VIEW explicit_v AS SELECT a,b FROM t");
    sql(&mut s, "BEGIN");
    sql(&mut s, "ALTER TABLE t DROP COLUMN a");
    sql(&mut s, "ALTER TABLE t RENAME COLUMN id TO z");
    let result = sql(&mut s, "SELECT * FROM v2");
    assert_eq!(
        result
            .columns
            .iter()
            .map(|c| c.name.as_str())
            .collect::<Vec<_>>(),
        vec!["z", "b"]
    );
    assert!(s.execute("SELECT * FROM explicit_v", &[], false).is_err());
    sql(&mut s, "ROLLBACK");
    assert_eq!(
        sql(&mut s, "SELECT * FROM explicit_v").rows,
        vec![vec![Cell::Int(10), Cell::Int(20)]]
    );
    sql(&mut s, "ALTER TABLE t DROP COLUMN a");
    sql(&mut s, "ALTER TABLE t RENAME COLUMN id TO z");
    sql(&mut s, "INSERT INTO t(b) VALUES(30)");
    assert_eq!(
        sql(&mut s, "SELECT z,b FROM v2 ORDER BY z").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(20)],
            vec![Cell::Int(2), Cell::Int(30)]
        ]
    );
    drop(s);
    f.engine.take();
    f.engine = Some(Engine::open(&f.path).unwrap());
    let mut s = f.session();
    sql(&mut s, "INSERT INTO t(b) VALUES(40)");
    assert_eq!(
        sql(&mut s, "SELECT z FROM t ORDER BY z").rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)], vec![Cell::Int(3)]]
    );
    sql(&mut s, "ALTER TABLE t DROP COLUMN z");
    sql(&mut s, "TRUNCATE TABLE t");
    sql(&mut s, "INSERT INTO t VALUES(50)");
    assert_eq!(
        sql(&mut s, "SELECT * FROM t").rows,
        vec![vec![Cell::Int(50)]]
    );
}

#[test]
fn dropping_primary_rekeys_rows_and_rename_errors_are_precise() {
    let f = Fixture::new();
    let mut s = f.session();
    sql(
        &mut s,
        "CREATE TABLE t(id BIGINT PRIMARY KEY,a INT,b INT,UNIQUE KEY ua(a,b))",
    );
    sql(&mut s, "INSERT INTO t VALUES(9223372036854775807,1,2)");
    sql(&mut s, "ALTER TABLE t DROP COLUMN id");
    sql(&mut s, "INSERT INTO t VALUES(2,3)");
    assert_eq!(
        s.execute("INSERT INTO t VALUES(1,2)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    sql(&mut s, "ALTER TABLE t RENAME COLUMN a TO a");
    assert_eq!(
        s.execute("ALTER TABLE t RENAME COLUMN a TO b", &[], false)
            .unwrap_err()
            .code,
        1060
    );
    assert_eq!(
        s.execute("ALTER TABLE t RENAME COLUMN missing TO z", &[], false)
            .unwrap_err()
            .code,
        1054
    );
    assert_eq!(
        s.execute("ALTER TABLE t DROP COLUMN missing", &[], false)
            .unwrap_err()
            .code,
        1091
    );
    assert_eq!(
        sql(&mut s, "SELECT * FROM t ORDER BY a").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(2)],
            vec![Cell::Int(2), Cell::Int(3)]
        ]
    );
}

#[test]
fn dropping_one_composite_primary_member_rekeys_the_remaining_primary() {
    let mut f = Fixture::new();
    let mut s = f.session();
    sql(
        &mut s,
        "CREATE TABLE t(id VARCHAR(20),part INT,u INT,PRIMARY KEY(id,part),KEY ku(u))",
    );
    sql(&mut s, "INSERT INTO t VALUES('a',1,10),('b',2,20)");
    sql(&mut s, "ALTER TABLE t DROP COLUMN part");
    assert_eq!(
        sql(&mut s, "SELECT id,u FROM t ORDER BY id").rows,
        vec![
            vec![Cell::Text("a".into()), Cell::Int(10)],
            vec![Cell::Text("b".into()), Cell::Int(20)],
        ]
    );
    let primary = sql(&mut s, "SHOW INDEX FROM t")
        .rows
        .into_iter()
        .filter(|row| row[2] == Cell::Text("PRIMARY".into()))
        .collect::<Vec<_>>();
    assert_eq!(primary.len(), 1);
    assert_eq!(primary[0][4], Cell::Text("id".into()));
    assert_eq!(
        sql(
            &mut s,
            "SELECT column_name FROM mo_catalog.mo_indexes WHERE name='ku' ORDER BY ordinal_position",
        )
        .rows,
        vec![
            vec![Cell::Text("u".into())],
            vec![Cell::Text("__mo_alias_id".into())],
        ]
    );
    assert_eq!(
        s.execute("INSERT INTO t VALUES('a',30)", &[], false)
            .unwrap_err()
            .code,
        1062
    );

    sql(&mut s, "CREATE TABLE pair(a INT,b INT,PRIMARY KEY(a,b))");
    sql(&mut s, "INSERT INTO pair VALUES(1,1),(1,2)");
    sql(&mut s, "BEGIN");
    assert_eq!(
        s.execute("ALTER TABLE pair DROP COLUMN b", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(
        sql(&mut s, "SELECT count(*) FROM pair").rows[0][0],
        Cell::Int(2)
    );
    sql(&mut s, "ROLLBACK");
    sql(&mut s, "DELETE FROM pair WHERE b=2");
    sql(&mut s, "ALTER TABLE pair DROP COLUMN b");
    assert_eq!(
        s.execute("INSERT INTO pair VALUES(1)", &[], false)
            .unwrap_err()
            .code,
        1062
    );

    drop(s);
    f.engine.take();
    f.engine = Some(Engine::open(&f.path).unwrap());
    let mut s = f.session();
    assert_eq!(
        s.execute("INSERT INTO t VALUES('b',40)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    sql(&mut s, "INSERT INTO t VALUES('c',40)");
    sql(&mut s, "INSERT INTO pair VALUES(2)");
}

#[test]
fn drop_upgrades_sequence_slots_only_on_commit() {
    let mut f = Fixture::new();
    let mut s = f.session();
    sql(
        &mut s,
        "CREATE TABLE t(a INT,b INT AUTO_INCREMENT,c INT AUTO_INCREMENT)",
    );
    sql(&mut s, "INSERT INTO t(a,b,c) VALUES(1,10,100)");
    sql(&mut s, "BEGIN");
    sql(&mut s, "ALTER TABLE t DROP COLUMN a");
    sql(&mut s, "ROLLBACK");
    drop(s);
    f.engine.take();
    let path = f.path.clone();
    let version = || {
        #[cfg(feature = "rocks-sql")]
        {
            let db = physical::open(&path);
            let bytes = db
                .get(physical::key("format", b"version"))
                .unwrap()
                .unwrap();
            u64::from_le_bytes(bytes.try_into().unwrap())
        }
        #[cfg(not(feature = "rocks-sql"))]
        {
            let db = redb::Database::open(path.join("mors.redb")).unwrap();
            let read = db.begin_read().unwrap();
            let format = read
                .open_table(TableDefinition::<&str, u64>::new("format"))
                .unwrap();
            format.get("version").unwrap().unwrap().value()
        }
    };
    assert_eq!(version(), 67);
    f.engine = Some(Engine::open(&f.path).unwrap());
    let mut s = f.session();
    sql(&mut s, "ALTER TABLE t DROP COLUMN a");
    sql(&mut s, "INSERT INTO t VALUES(NULL,NULL)");
    sql(&mut s, "ALTER TABLE t DROP COLUMN b");
    sql(&mut s, "INSERT INTO t VALUES(NULL)");
    assert_eq!(
        sql(&mut s, "SELECT c FROM t ORDER BY c").rows,
        vec![
            vec![Cell::Int(100)],
            vec![Cell::Int(101)],
            vec![Cell::Int(102)]
        ]
    );
    drop(s);
    f.engine.take();
    assert_eq!(version(), 67);
    f.engine = Some(Engine::open(&f.path).unwrap());
    let mut s = f.session();
    sql(&mut s, "INSERT INTO t VALUES(NULL)");
    assert_eq!(
        sql(&mut s, "SELECT c FROM t WHERE c=103").rows,
        vec![vec![Cell::Int(103)]]
    );
}

#[test]
fn drop_does_not_hide_missing_or_extra_index_entries() {
    #[cfg(not(feature = "rocks-sql"))]
    let catalog = TableDefinition::<&str, &[u8]>::new("catalog_v1");
    #[cfg(not(feature = "rocks-sql"))]
    let entries = TableDefinition::<&str, u8>::new("secondary_indexes_v1");
    for corruption in ["missing", "extra"] {
        let mut f = Fixture::new();
        let mut s = f.session();
        sql(&mut s, "CREATE TABLE t(a INT,b INT,KEY idx(a,b))");
        sql(&mut s, "INSERT INTO t VALUES(1,2)");
        drop(s);
        f.engine.take();
        let original;
        #[cfg(feature = "rocks-sql")]
        {
            let db = physical::open(&f.path);
            original = db
                .get(physical::key("catalog_v1", b"default.t"))
                .unwrap()
                .unwrap();
            let table = "secondary_indexes_v1";
            if corruption == "missing" {
                let key = physical::keys_in(&db, table).into_iter().next().unwrap();
                db.delete(physical::key(table, key.as_bytes())).unwrap();
            } else {
                db.put(
                    physical::key(table, b"default.t/idx/unexpected/8000000000000001"),
                    [1],
                )
                .unwrap();
            }
        }
        #[cfg(not(feature = "rocks-sql"))]
        {
            let db = redb::Database::open(f.path.join("mors.redb")).unwrap();
            let tx = db.begin_write().unwrap();
            original = tx
                .open_table(catalog)
                .unwrap()
                .get("default.t")
                .unwrap()
                .unwrap()
                .value()
                .to_vec();
            let mut index = tx.open_table(entries).unwrap();
            if corruption == "missing" {
                let key = index
                    .iter()
                    .unwrap()
                    .next()
                    .unwrap()
                    .unwrap()
                    .0
                    .value()
                    .to_owned();
                index.remove(key.as_str()).unwrap();
            } else {
                index
                    .insert("default.t/idx/unexpected/8000000000000001", 1)
                    .unwrap();
            }
            drop(index);
            tx.commit().unwrap();
        }
        f.engine = Some(Engine::open(&f.path).unwrap());
        let mut s = f.session();
        let error = s
            .execute("ALTER TABLE t DROP COLUMN b", &[], false)
            .unwrap_err();
        assert_eq!(error.code, 1105, "{error:?}");
        assert!(error.message.contains("secondary index entry"), "{error:?}");
        drop(s);
        f.engine.take();
        #[cfg(feature = "rocks-sql")]
        assert_eq!(
            physical::open(&f.path)
                .get(physical::key("catalog_v1", b"default.t"))
                .unwrap()
                .unwrap(),
            original
        );
        #[cfg(not(feature = "rocks-sql"))]
        {
            let db = redb::Database::open(f.path.join("mors.redb")).unwrap();
            let read = db.begin_read().unwrap();
            assert_eq!(
                read.open_table(catalog)
                    .unwrap()
                    .get("default.t")
                    .unwrap()
                    .unwrap()
                    .value(),
                original
            );
        }
    }
}

#[test]
#[ignore = "requires MORS_OLD_BINARY pointing at the v58 reader"]
fn v58_reader_refuses_slots_created_by_drop() {
    let mut f = Fixture::new();
    let mut s = f.session();
    sql(&mut s, "CREATE TABLE t(a INT,id INT AUTO_INCREMENT)");
    sql(&mut s, "ALTER TABLE t DROP COLUMN a");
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
