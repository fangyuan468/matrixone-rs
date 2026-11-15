mod common;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};
use redb::{ReadableDatabase, TableDefinition};

#[test]
fn boolean_columns_comparisons_defaults_and_restart() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE t(id INT PRIMARY KEY, a BOOL, b BOOLEAN DEFAULT true)",
    );
    sql(
        &mut session,
        "INSERT INTO t VALUES(1,0,1),(2,true,false),(3,'2','false'),(4,NULL,NULL)",
    );
    let rows = sql(&mut session, "SELECT a,b FROM t ORDER BY id");
    assert_eq!(
        rows.columns
            .iter()
            .map(|c| c.kind.as_str())
            .collect::<Vec<_>>(),
        vec!["boolean", "boolean"]
    );
    assert_eq!(
        rows.rows,
        vec![
            vec![Cell::Int(0), Cell::Int(1)],
            vec![Cell::Int(1), Cell::Int(0)],
            vec![Cell::Int(1), Cell::Int(0)],
            vec![Cell::Null, Cell::Null]
        ]
    );
    assert_eq!(
        sql(&mut session, "SELECT id FROM t WHERE a=2 ORDER BY id").rows,
        vec![vec![Cell::Int(2)], vec![Cell::Int(3)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT id FROM t WHERE a IN (0,2) ORDER BY id"
        )
        .rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)], vec![Cell::Int(3)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT a,COUNT(*) FROM t GROUP BY a ORDER BY a"
        )
        .rows,
        vec![
            vec![Cell::Null, Cell::Int(1)],
            vec![Cell::Int(0), Cell::Int(1)],
            vec![Cell::Int(1), Cell::Int(2)]
        ]
    );
    let extrema = sql(&mut session, "SELECT MIN(a),MAX(b) FROM t");
    assert_eq!(
        extrema
            .columns
            .iter()
            .map(|c| c.kind.as_str())
            .collect::<Vec<_>>(),
        vec!["boolean", "boolean"]
    );
    assert_eq!(extrema.rows, vec![vec![Cell::Int(0), Cell::Int(1)]]);
    assert_eq!(
        sql(
            &mut session,
            "SELECT CAST(2 AS BOOL),CAST('false' AS BOOLEAN)"
        )
        .rows,
        vec![vec![Cell::Int(1), Cell::Int(0)]]
    );
    assert!(
        session
            .execute("SELECT a FROM t WHERE a=0.5", &[], false)
            .is_err()
    );
    for (operator, name) in [("-", "unary_minus"), ("+", "unary_plus")] {
        let error = session
            .execute(&format!("SELECT {operator}a FROM t"), &[], false)
            .unwrap_err();
        assert_eq!(error.code, 20203);
        assert_eq!(error.state, "HY000");
        assert_eq!(
            error.message,
            format!("invalid argument operator {name}, bad value [BOOL]")
        );
    }
    assert!(
        session
            .execute("INSERT INTO t VALUES(5,2,1)", &[], false)
            .is_err()
    );
    assert!(
        session
            .execute("INSERT INTO t VALUES(5,?,1)", &[Cell::Int(2)], false)
            .is_err()
    );
    assert!(
        session
            .execute("INSERT INTO t VALUES(5,'invalid',1)", &[], false)
            .is_err()
    );
    assert!(
        session
            .execute("CREATE TABLE bad(a BOOL AUTO_INCREMENT)", &[], false)
            .is_err()
    );
    sql(&mut session, "BEGIN");
    sql(&mut session, "UPDATE t SET a=true WHERE id=1");
    sql(&mut session, "ROLLBACK");
    sql(
        &mut session,
        "ALTER TABLE t ADD COLUMN c BOOL DEFAULT false",
    );
    sql(&mut session, "CREATE VIEW v AS SELECT a,b,c FROM t");
    sql(&mut session, "CREATE TABLE pk(a BOOL PRIMARY KEY)");
    sql(&mut session, "INSERT INTO pk VALUES(0),(1)");
    assert_eq!(
        sql(&mut session, "SELECT a FROM pk WHERE a=2").rows,
        vec![vec![Cell::Int(1)]]
    );
    let duplicate = session
        .execute("INSERT INTO pk VALUES(0)", &[], false)
        .unwrap_err();
    assert_eq!(
        (duplicate.code, duplicate.message.as_str()),
        (1062, "Duplicate entry 'false' for key 'a'")
    );
    drop(session);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    assert_eq!(
        sql(&mut session, "SELECT a,b,c FROM v WHERE a=0").rows,
        vec![vec![Cell::Int(0), Cell::Int(1), Cell::Int(0)]]
    );
    sql(&mut session, "INSERT INTO t(id,a) VALUES(5,1)");
    assert_eq!(
        sql(&mut session, "SELECT b,c FROM t WHERE id=5").rows,
        vec![vec![Cell::Int(1), Cell::Int(0)]]
    );
}

#[test]
fn failed_boolean_ddl_does_not_upgrade() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE t(id INT)");
    sql(&mut session, "CREATE TABLE IF NOT EXISTS t(b BOOL)");
    assert!(
        session
            .execute("ALTER TABLE t ADD COLUMN id BOOL", &[], false)
            .is_err()
    );
    assert!(
        session
            .execute("CREATE TABLE invalid(b BOOL DEFAULT 2)", &[], false)
            .is_err()
    );
    drop(session);
    assert_eq!(version(&mut fixture), 67);
}

fn version(fixture: &mut Fixture) -> u64 {
    fixture.engine.take();
    let db = redb::Database::open(fixture.path.join("mors.redb")).unwrap();
    let tx = db.begin_read().unwrap();
    let format = tx
        .open_table(TableDefinition::<&str, u64>::new("format"))
        .unwrap();
    format.get("version").unwrap().unwrap().value()
}

#[test]
#[ignore = "requires MORS_OLD_BINARY pointing at the v54 reader"]
fn v54_reader_refuses_boolean_table_column_and_view() {
    for statement in [
        "CREATE TABLE valueset(b BOOL)",
        "ALTER TABLE existing ADD COLUMN b BOOL",
        "CREATE VIEW valueset AS SELECT b FROM existing",
    ] {
        let mut fixture = Fixture::new();
        let mut session = fixture.session();
        if statement.starts_with("CREATE VIEW") {
            sql(&mut session, "CREATE TABLE existing(b BOOL)");
        } else {
            sql(&mut session, "CREATE TABLE existing(id INT)");
        }
        sql(&mut session, statement);
        drop(session);
        assert_eq!(version(&mut fixture), 67, "{statement}");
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
        assert!(!output.status.success(), "{statement}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("unsupported storage format"),
            "{statement}"
        );
    }
}
