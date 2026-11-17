mod common;
use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};
use redb::{ReadableDatabase, TableDefinition};

fn version(fixture: &mut Fixture) -> u64 {
    fixture.engine.take();
    let db = redb::Database::open(fixture.path.join("mors.redb")).unwrap();
    let tx = db.begin_read().unwrap();
    let value = tx
        .open_table(TableDefinition::<&str, u64>::new("format"))
        .unwrap()
        .get("version")
        .unwrap()
        .unwrap()
        .value();
    drop(tx);
    drop(db);
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    value
}

#[test]
fn narrow_values_range_queries_atomicity_and_restart() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE legacy(id INT PRIMARY KEY)");
    sql(&mut session, "INSERT INTO legacy VALUES(7)");
    sql(
        &mut session,
        "CREATE TABLE n(id INT PRIMARY KEY, a TINYINT(3), b TINYINT UNSIGNED, c SMALLINT, d SMALLINT(6) UNSIGNED)",
    );
    sql(
        &mut session,
        "INSERT INTO n VALUES(1,-128,255,-32768,65535),(2,127,0,32767,0),(3,NULL,NULL,NULL,NULL)",
    );
    let rows = sql(&mut session, "SELECT a,b,c,d FROM n ORDER BY id").rows;
    assert_eq!(
        rows[0],
        vec![
            Cell::Int(-128),
            Cell::Int(255),
            Cell::Int(-32768),
            Cell::Int(65535)
        ]
    );
    assert_eq!(
        rows[1],
        vec![Cell::Int(127), Cell::Int(0), Cell::Int(32767), Cell::Int(0)]
    );
    assert_eq!(rows[2], vec![Cell::Null; 4]);
    let result = sql(&mut session, "SELECT min(a),max(b),min(c),max(d) FROM n");
    assert_eq!(result.rows[0], rows[0]);
    assert_eq!(
        result
            .columns
            .iter()
            .map(|c| c.kind.as_str())
            .collect::<Vec<_>>(),
        ["int8", "uint8", "int16", "uint16"]
    );
    assert_eq!(
        sql(&mut session, "SELECT count(*) FROM n WHERE b IN (0,255)").rows,
        vec![vec![Cell::Int(2)]]
    );
    let prepared = session
        .execute("SELECT a,b,c,d FROM n WHERE id=?", &[], true)
        .unwrap();
    assert_eq!(
        prepared
            .columns
            .iter()
            .map(|c| c.kind.as_str())
            .collect::<Vec<_>>(),
        ["int8", "uint8", "int16", "uint16"]
    );
    assert_eq!(
        session
            .execute("SELECT a,b,c,d FROM n WHERE id=?", &[Cell::Int(1)], false)
            .unwrap()
            .rows[0],
        rows[0]
    );
    for (statement, typ, value) in [
        ("INSERT INTO n VALUES(4,-129,0,0,0)", "int8", "-129"),
        ("INSERT INTO n VALUES(4,128,0,0,0)", "int8", "128"),
        ("INSERT INTO n VALUES(4,0,-1,0,0)", "uint8", "-1"),
        ("INSERT INTO n VALUES(4,0,256,0,0)", "uint8", "256"),
        ("INSERT INTO n VALUES(4,0,0,-32769,0)", "int16", "-32769"),
        ("INSERT INTO n VALUES(4,0,0,32768,0)", "int16", "32768"),
        ("INSERT INTO n VALUES(4,0,0,0,-1)", "uint16", "-1"),
        ("INSERT INTO n VALUES(4,0,0,0,65536)", "uint16", "65536"),
        (
            "INSERT INTO n VALUES(4,0,0,0,0),(5,0,0,0,65536)",
            "uint16",
            "65536",
        ),
        ("UPDATE n SET b=256", "uint8", "256"),
    ] {
        let error = session.execute(statement, &[], false).unwrap_err();
        assert_eq!((error.code, error.state), (1690, "22001"), "{statement}");
        assert_eq!(
            error.message,
            format!("data out of range: data type {typ}, value '{value}'")
        );
        assert_eq!(
            sql(&mut session, "SELECT a,b,c,d FROM n ORDER BY id").rows,
            rows
        );
    }
    sql(&mut session, "BEGIN");
    sql(&mut session, "UPDATE n SET a=0 WHERE id=1");
    sql(&mut session, "ROLLBACK");
    drop(session);
    assert_eq!(version(&mut fixture), 67);
    let mut session = fixture.session();
    assert_eq!(
        sql(&mut session, "SELECT a,b,c,d FROM n ORDER BY id").rows,
        rows
    );
    assert_eq!(
        sql(&mut session, "SELECT id FROM legacy").rows,
        vec![vec![Cell::Int(7)]]
    );
    sql(&mut session, "DROP TABLE n");
    drop(session);
    assert_eq!(version(&mut fixture), 67, "reader gate must not decrease");
}

#[test]
fn narrow_primary_keys_auto_increment_and_add_column() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY)");
    sql(&mut session, "INSERT INTO t VALUES(1)");
    sql(&mut session, "ALTER TABLE t ADD COLUMN v SMALLINT UNSIGNED");
    sql(&mut session, "UPDATE t SET v=65535 WHERE id=1");
    sql(
        &mut session,
        "CREATE TABLE generated(id TINYINT UNSIGNED PRIMARY KEY AUTO_INCREMENT) AUTO_INCREMENT=255",
    );
    assert_eq!(
        sql(&mut session, "INSERT INTO generated VALUES(NULL)").insert_id,
        255
    );
    assert_eq!(
        session
            .execute("INSERT INTO generated VALUES(NULL)", &[], false)
            .unwrap_err()
            .code,
        1690
    );
    sql(
        &mut session,
        "CREATE TABLE signed_key(id SMALLINT PRIMARY KEY)",
    );
    sql(
        &mut session,
        "INSERT INTO signed_key VALUES(-32768),(32767)",
    );
    assert!(
        session
            .execute("INSERT INTO signed_key VALUES(32767)", &[], false)
            .is_err()
    );
    drop(session);
    assert_eq!(version(&mut fixture), 67);
    let mut session = fixture.session();
    assert_eq!(
        sql(&mut session, "SELECT v FROM t").rows,
        vec![vec![Cell::Int(65535)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT id FROM generated").rows,
        vec![vec![Cell::Int(255)]]
    );
}

#[test]
fn failed_and_noop_ddl_does_not_upgrade_format() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE t(id INT)");
    assert!(
        session
            .execute("CREATE TABLE t(v TINYINT)", &[], false)
            .is_err()
    );
    sql(&mut session, "CREATE TABLE IF NOT EXISTS t(v TINYINT)");
    assert!(
        session
            .execute(
                "CREATE TABLE bad(v TINYINT(9223372036854775808))",
                &[],
                false
            )
            .is_err()
    );
    drop(session);
    assert_eq!(version(&mut fixture), 67);
}

#[test]
#[ignore = "requires MORS_OLD_BINARY pointing at the v45 reader"]
fn v45_reader_refuses_narrow_integer_format() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE t(v TINYINT UNSIGNED)");
    drop(session);
    fixture.engine.take();
    let output = std::process::Command::new(std::env::var("MORS_OLD_BINARY").unwrap())
        .args([
            "serve",
            "--data",
            fixture.path.to_str().unwrap(),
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
