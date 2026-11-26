mod common;
#[path = "common/physical.rs"]
#[allow(dead_code)]
mod physical;
use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};
#[cfg(not(feature = "rocks-sql"))]
use redb::TableDefinition;

#[test]
fn varchar_unicode_parameters_atomic_writes_and_restart() {
    let mut f = Fixture::new();
    let mut s = f.session();
    sql(
        &mut s,
        "CREATE TABLE strings(id INT PRIMARY KEY, name VARCHAR(3), required VARCHAR(1) NOT NULL)",
    );
    sql(
        &mut s,
        "INSERT INTO strings VALUES(1,'中🙂文','甲'),(2,'a  ','y'),(3,'','z')",
    );
    s.execute(
        "INSERT INTO strings VALUES(?,?,?)",
        &[
            Cell::Int(4),
            Cell::Text("e\u{301}🙂".into()),
            Cell::Text("q".into()),
        ],
        false,
    )
    .unwrap();
    let rows = sql(&mut s, "SELECT name,required FROM strings ORDER BY id").rows;
    assert_eq!(rows[0][0], Cell::Text("中🙂文".into()));
    assert_eq!(rows[1][0], Cell::Text("a  ".into()));
    assert_eq!(rows[2][0], Cell::Text(String::new()));
    assert_eq!(rows[3][0], Cell::Text("e\u{301}🙂".into()));
    let empty = sql(&mut s, "SELECT name,required FROM strings WHERE id=99");
    assert!(empty.rows.is_empty());
    assert!(empty.columns.iter().all(|c| c.kind == "varchar"));
    let prepared = s
        .execute("SELECT name FROM strings WHERE id=?", &[], true)
        .unwrap();
    assert_eq!(prepared.columns[0].kind, "varchar");
    for (statement, code) in [
        (
            "INSERT INTO strings VALUES(5,'ok','x'),(6,'中文🙂x','x')",
            20101,
        ),
        ("UPDATE strings SET required='a',name='four'", 1406),
    ] {
        assert_eq!(s.execute(statement, &[], false).unwrap_err().code, code);
        assert_eq!(
            sql(&mut s, "SELECT name,required FROM strings ORDER BY id").rows,
            rows
        );
    }
    assert_eq!(
        s.execute("INSERT INTO strings VALUES(5,'ok',NULL)", &[], false)
            .unwrap_err()
            .code,
        3819
    );
    sql(&mut s, "INSERT INTO strings VALUES(5,123,'x')");
    assert_eq!(
        sql(&mut s, "SELECT name FROM strings WHERE id=5").rows,
        vec![vec![Cell::Text("123".into())]]
    );
    sql(&mut s, "DELETE FROM strings WHERE id=5");
    sql(&mut s, "BEGIN");
    sql(&mut s, "INSERT INTO strings VALUES(5,NULL,'x')");
    assert_eq!(
        s.execute(
            "INSERT INTO strings VALUES(6,'ok','x'),(7,'long','x')",
            &[],
            false
        )
        .unwrap_err()
        .code,
        20101
    );
    assert_eq!(
        sql(&mut s, "SELECT id FROM strings WHERE id>5").rows.len(),
        0
    );
    sql(&mut s, "COMMIT");
    sql(&mut s, "BEGIN");
    sql(&mut s, "UPDATE strings SET name='新🙂字' WHERE id=1");
    sql(&mut s, "ROLLBACK");
    assert_eq!(
        sql(&mut s, "SELECT name FROM strings WHERE id=1").rows[0][0],
        rows[0][0]
    );
    drop(s);
    f.engine.take();
    f.engine = Some(Engine::open(&f.path).unwrap());
    let mut s = f.session();
    assert_eq!(
        sql(&mut s, "SELECT name FROM strings WHERE id=1").rows[0][0],
        rows[0][0]
    );
    assert_eq!(
        s.execute("UPDATE strings SET name='四个字符' WHERE id=1", &[], false)
            .unwrap_err()
            .code,
        1406
    );
    sql(
        &mut s,
        "CREATE TABLE defaults(s VARCHAR, maxlen VARCHAR(65535))",
    );
    sql(&mut s, "INSERT INTO defaults VALUES('value',NULL)");
    // Bytes and SQL tokens remain data after typed parameter binding.
    s.execute(
        "UPDATE strings SET name=? WHERE id=?",
        &[Cell::Text("'\\;".into()), Cell::Int(2)],
        false,
    )
    .unwrap();
    assert_eq!(
        sql(&mut s, "SELECT name FROM strings WHERE id=2").rows[0][0],
        Cell::Text("'\\;".into())
    );
}

fn version(f: &mut Fixture) -> u64 {
    f.engine.take();
    let value = physical::format_version(&f.path);
    f.engine = Some(Engine::open(&f.path).unwrap());
    value
}

#[test]
fn varchar_format_upgrade_is_atomic_monotonic_and_sequences_are_optional() {
    let mut f = Fixture::new();
    let mut s = f.session();
    sql(&mut s, "CREATE TABLE legacy(id INT PRIMARY KEY)");
    for statement in [
        "CREATE TABLE bad(s VARCHAR(0))",
        "CREATE TABLE bad(s VARCHAR(65536))",
        "CREATE TABLE bad(s VARCHAR(MAX))",
        "CREATE TABLE bad(s VARCHAR(3) COLLATE utf8mb4_bin)",
        "CREATE TABLE bad(s VARCHAR(3) AUTO_INCREMENT)",
    ] {
        assert!(s.execute(statement, &[], false).is_err(), "{statement}");
    }
    assert!(
        s.execute("CREATE TABLE legacy(s VARCHAR(3))", &[], false)
            .is_err()
    );
    sql(&mut s, "CREATE TABLE IF NOT EXISTS legacy(s VARCHAR(3))");
    drop(s);
    assert_eq!(
        version(&mut f),
        67,
        "failed/no-op DDL must not raise format"
    );
    let mut s = f.session();
    sql(&mut s, "CREATE TABLE v64(v VECF64(2))");
    drop(s);
    assert_eq!(version(&mut f), 67);
    let mut s = f.session();
    sql(&mut s, "CREATE TABLE strings(s VARCHAR(3))");
    sql(&mut s, "INSERT INTO strings VALUES('中🙂文'),(NULL)");
    drop(s);
    assert_eq!(version(&mut f), 67);
    assert!(
        !f.path.join("sequences.redb").exists(),
        "VARCHAR-only store must remain single-file"
    );
    let mut s = f.session();
    assert_eq!(
        sql(&mut s, "SELECT s FROM strings WHERE s IS NOT NULL").rows,
        vec![vec![Cell::Text("中🙂文".into())]]
    );
    sql(&mut s, "CREATE TABLE later(v VECF64(1))");
    sql(
        &mut s,
        "CREATE TABLE generated(id INT PRIMARY KEY AUTO_INCREMENT)",
    );
    assert_eq!(sql(&mut s, "INSERT INTO generated VALUES()").insert_id, 1);
    sql(&mut s, "DROP TABLE strings");
    drop(s);
    assert_eq!(
        version(&mut f),
        67,
        "vector/auto DDL and drops must not downgrade the creation-metadata format"
    );
    let mut s = f.session();
    assert_eq!(sql(&mut s, "INSERT INTO generated VALUES()").insert_id, 2);
    drop(s);
    f.engine.take();
    // Corrupt the format metadata as a fault fixture. Existing auto schemas may
    // not become unbound merely because v4 also supports non-sequence stores.
    #[cfg(feature = "rocks-sql")]
    physical::open(&f.path)
        .delete(physical::key("format", b"sequence_id_hi"))
        .unwrap();
    #[cfg(not(feature = "rocks-sql"))]
    {
        let db = redb::Database::open(f.path.join("mors.redb")).unwrap();
        let tx = db.begin_write().unwrap();
        let mut format = tx
            .open_table(TableDefinition::<&str, u64>::new("format"))
            .unwrap();
        format.remove("sequence_id_hi").unwrap();
        drop(format);
        tx.commit().unwrap();
        drop(db);
    }
    assert!(Engine::open(&f.path).is_err(), "partial identity accepted");
    #[cfg(feature = "rocks-sql")]
    physical::open(&f.path)
        .delete(physical::key("format", b"sequence_id_lo"))
        .unwrap();
    #[cfg(not(feature = "rocks-sql"))]
    {
        let db = redb::Database::open(f.path.join("mors.redb")).unwrap();
        let tx = db.begin_write().unwrap();
        tx.open_table(TableDefinition::<&str, u64>::new("format"))
            .unwrap()
            .remove("sequence_id_lo")
            .unwrap();
        tx.commit().unwrap();
        drop(db);
    }
    assert!(
        Engine::open(&f.path).is_err(),
        "auto schema with both identities missing accepted"
    );
}
