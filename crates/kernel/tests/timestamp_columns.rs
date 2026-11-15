mod common;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};
use redb::{ReadableDatabase, TableDefinition};

fn timestamp(value: &str) -> Cell {
    Cell::Timestamp(value.into())
}

#[test]
fn session_time_zones_defaults_comparison_views_and_restart() {
    let mut fixture = Fixture::new();
    let mut a = fixture.session();
    let mut b = fixture.session();
    sql(&mut a, "SET time_zone='+08:00'");
    sql(
        &mut a,
        "CREATE TABLE t(id INT PRIMARY KEY, ts TIMESTAMP(3) DEFAULT '2024-01-01 12:00:00.1234', dt DATETIME(3))",
    );
    sql(
        &mut a,
        "INSERT INTO t(id,dt) VALUES(1,'2024-01-01 12:00:00.1234')",
    );
    assert_eq!(
        sql(&mut a, "SELECT ts FROM t").rows,
        vec![vec![timestamp("2024-01-01 12:00:00.123000")]]
    );
    assert_eq!(
        sql(&mut b, "SELECT ts FROM t").rows,
        vec![vec![timestamp("2024-01-01 04:00:00.123000")]]
    );
    assert_eq!(
        sql(
            &mut b,
            "SELECT id FROM t WHERE ts='2024-01-01 04:00:00.123'"
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
    assert!(
        sql(
            &mut a,
            "SELECT id FROM t WHERE ts='2024-01-01 04:00:00.123'"
        )
        .rows
        .is_empty()
    );
    let prepared = "INSERT INTO t(id,ts,dt) VALUES(?,?,?)";
    assert_eq!(a.execute(prepared, &[], true).unwrap().parameters, 3);
    a.execute(
        prepared,
        &[
            Cell::Int(2),
            Cell::Text("2024-01-01 20:00:00.1234".into()),
            Cell::Text("2024-01-01 12:00:00.1234".into()),
        ],
        false,
    )
    .unwrap();
    sql(&mut a, "CREATE VIEW v AS SELECT ts FROM t");
    assert_eq!(
        sql(&mut b, "SELECT MIN(ts),MAX(ts) FROM v").rows,
        vec![vec![
            timestamp("2024-01-01 04:00:00.123000"),
            timestamp("2024-01-01 12:00:00.123000")
        ]]
    );
    sql(
        &mut a,
        "ALTER TABLE t ADD COLUMN added TIMESTAMP(3) DEFAULT '2024-06-01 12:00:00'",
    );
    assert_eq!(
        sql(&mut b, "SELECT added FROM t ORDER BY id").rows,
        vec![vec![timestamp("2024-06-01 04:00:00.000000")]; 2]
    );
    sql(&mut b, "INSERT INTO t(id,ts) VALUES(3,DEFAULT)");
    assert_eq!(
        sql(&mut b, "SELECT ts,added FROM t WHERE id=3").rows,
        vec![vec![
            timestamp("2024-01-01 04:00:00.123000"),
            timestamp("2024-06-01 04:00:00.000000")
        ]]
    );
    sql(&mut a, "CREATE TABLE pk(t TIMESTAMP PRIMARY KEY)");
    sql(&mut a, "INSERT INTO pk VALUES('2024-01-01 12:00:00')");
    assert!(
        b.execute("INSERT INTO pk VALUES('2024-01-01 04:00:00')", &[], false)
            .is_err()
    );
    drop((a, b));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut restarted = fixture.session();
    assert_eq!(
        sql(&mut restarted, "SELECT ts FROM t WHERE id=1").rows,
        vec![vec![timestamp("2024-01-01 04:00:00.123000")]]
    );
    sql(&mut restarted, "INSERT INTO t(id) VALUES(4)");
    assert_eq!(
        sql(&mut restarted, "SELECT added FROM t WHERE id=4").rows,
        vec![vec![timestamp("2024-06-01 04:00:00.000000")]]
    );
}

#[test]
fn session_time_zone_boundaries_and_dst_rejection_are_atomic() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE t(ts TIMESTAMP(6))");
    sql(&mut session, "SET time_zone='America/New_York'");
    sql(&mut session, "INSERT INTO t VALUES('2024-07-01 12:00:00')");
    for value in ["2024-03-10 02:30:00", "2024-11-03 01:30:00"] {
        assert!(
            session
                .execute(&format!("INSERT INTO t VALUES('{value}')"), &[], false)
                .is_err()
        );
    }
    assert!(
        session
            .execute("SET time_zone='-14:00'", &[], false)
            .is_err()
    );
    assert_eq!(
        sql(&mut session, "SELECT @@time_zone").rows,
        vec![vec![Cell::Text("America/New_York".into())]]
    );
    sql(&mut session, "SET time_zone='UTC'");
    assert_eq!(
        sql(&mut session, "SELECT ts FROM t").rows,
        vec![vec![timestamp("2024-07-01 16:00:00.000000")]]
    );
    assert!(
        session
            .execute("INSERT INTO t VALUES('1969-12-31 23:59:59')", &[], false)
            .is_err()
    );
    sql(&mut session, "SET time_zone='+14:00'");
    assert_eq!(
        sql(&mut session, "SELECT @@time_zone").rows,
        vec![vec![Cell::Text("+14:00".into())]]
    );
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
fn failed_or_noop_timestamp_ddl_does_not_upgrade() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE t(id INT)");
    sql(&mut session, "CREATE TABLE IF NOT EXISTS t(ts TIMESTAMP)");
    assert!(
        session
            .execute("ALTER TABLE t ADD COLUMN id TIMESTAMP", &[], false)
            .is_err()
    );
    assert!(
        session
            .execute(
                "CREATE TABLE bad(ts TIMESTAMP DEFAULT '1960-01-01')",
                &[],
                false
            )
            .is_err()
    );
    drop(session);
    assert_eq!(version(&mut fixture), 67);
}

#[test]
#[ignore = "requires MORS_OLD_BINARY pointing at the v53 reader"]
fn v53_reader_refuses_timestamp_table_column_and_view() {
    for statement in [
        "CREATE TABLE times(ts TIMESTAMP(3))",
        "ALTER TABLE existing ADD COLUMN ts TIMESTAMP(3)",
        "CREATE VIEW times AS SELECT ts FROM existing",
    ] {
        let mut fixture = Fixture::new();
        let mut session = fixture.session();
        if statement.starts_with("CREATE VIEW") {
            sql(&mut session, "CREATE TABLE existing(ts TIMESTAMP(3))");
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
