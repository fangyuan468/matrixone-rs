mod common;
use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};
use redb::{ReadableDatabase, TableDefinition};

#[test]
fn decimal_values_recovery_and_failure_are_atomic() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE d(id INT PRIMARY KEY,a DECIMAL(10,2),b DECIMAL(65,30))",
    );
    sql(
        &mut session,
        "CREATE TABLE empty_decimal(d DECIMAL(65,30),f DOUBLE)",
    );
    for statement in [
        "SELECT d FROM empty_decimal WHERE d=12345678901234567890123456789012345.123456789012345678901234567890",
        "SELECT d FROM empty_decimal WHERE d=1e0",
        "SELECT d FROM empty_decimal WHERE d=f",
        "UPDATE empty_decimal SET d=f",
    ] {
        assert_eq!(
            session.execute(statement, &[], false).unwrap_err().code,
            1235
        );
    }
    sql(
        &mut session,
        "INSERT INTO d VALUES(1,1.235,12345678901234567890123456789012345.123456789012345678901234567890),(2,-1.235,-0.000000000000000000000000000005),(3,NULL,NULL)",
    );
    let original = sql(&mut session, "SELECT a,b FROM d ORDER BY id");
    assert_eq!(original.columns[0].kind, "decimal");
    assert_eq!(original.columns[0].length, Some(10));
    assert_eq!(original.columns[0].scale, Some(2));
    assert_eq!(original.rows[0][0], Cell::Decimal("1.24".into()));
    assert_eq!(original.rows[1][0], Cell::Decimal("-1.24".into()));
    assert_eq!(original.rows[2], vec![Cell::Null, Cell::Null]);
    assert_eq!(
        sql(
            &mut session,
            "SELECT id FROM d WHERE a IN (1.24) ORDER BY id"
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT id FROM d WHERE b='12345678901234567890123456789012345.123456789012345678901234567890'").rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(session.execute("SELECT id FROM d WHERE b=12345678901234567890123456789012345.123456789012345678901234567890", &[], false).unwrap_err().code, 1235);
    assert_eq!(
        sql(&mut session, "SELECT MIN(a),MAX(a) FROM d").rows,
        vec![vec![
            Cell::Decimal("-1.24".into()),
            Cell::Decimal("1.24".into())
        ]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT a,COUNT(*) FROM d GROUP BY a ORDER BY a"
        )
        .rows
        .len(),
        3
    );
    for statement in [
        "INSERT INTO d VALUES(4,99999999.995,0)",
        "UPDATE d SET a='bad' WHERE id=1",
    ] {
        assert_eq!(
            session.execute(statement, &[], false).unwrap_err().code,
            20301
        );
        assert_eq!(
            sql(&mut session, "SELECT a,b FROM d ORDER BY id").rows,
            original.rows
        );
    }
    let arithmetic = sql(&mut session, "SELECT a+1 FROM d ORDER BY id");
    assert_eq!(arithmetic.columns[0].kind, "decimal");
    assert_eq!(arithmetic.columns[0].length, Some(38));
    assert_eq!(arithmetic.columns[0].scale, Some(2));
    assert_eq!(
        arithmetic.rows,
        vec![
            vec![Cell::Decimal("2.24".into())],
            vec![Cell::Decimal("-0.24".into())],
            vec![Cell::Null]
        ]
    );
    sql(&mut session, "BEGIN");
    sql(&mut session, "UPDATE d SET a=a+1 WHERE id=1");
    assert_eq!(
        sql(&mut session, "SELECT a FROM d WHERE id=1").rows,
        vec![vec![Cell::Decimal("2.24".into())]]
    );
    sql(&mut session, "ROLLBACK");
    assert_eq!(
        sql(&mut session, "SELECT a,b FROM d ORDER BY id").rows,
        original.rows
    );
    drop(session);
    fixture.engine.take();
    let db = redb::Database::open(fixture.path.join("mors.redb")).unwrap();
    let tx = db.begin_read().unwrap();
    let format = tx
        .open_table(TableDefinition::<&str, u64>::new("format"))
        .unwrap();
    assert_eq!(format.get("version").unwrap().unwrap().value(), 67);
    drop(format);
    drop(tx);
    drop(db);
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    assert_eq!(
        sql(&mut session, "SELECT a,b FROM d ORDER BY id").rows,
        original.rows
    );
}

#[test]
fn invalid_or_noop_decimal_ddl_does_not_upgrade_format() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE existing(id INT)");
    for statement in [
        "CREATE TABLE invalid(v DECIMAL(66,0))",
        "CREATE TABLE invalid(v DECIMAL(3,4))",
    ] {
        assert!(session.execute(statement, &[], false).is_err());
    }
    sql(
        &mut session,
        "CREATE TABLE IF NOT EXISTS existing(v DECIMAL(10,2))",
    );
    drop(session);
    fixture.engine.take();
    let db = redb::Database::open(fixture.path.join("mors.redb")).unwrap();
    let tx = db.begin_read().unwrap();
    let format = tx
        .open_table(TableDefinition::<&str, u64>::new("format"))
        .unwrap();
    assert_eq!(format.get("version").unwrap().unwrap().value(), 67);
}

#[test]
#[ignore = "requires MORS_OLD_BINARY pointing at the v48 reader"]
fn v48_reader_refuses_decimal_format() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE t(v DECIMAL(65,30))");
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
