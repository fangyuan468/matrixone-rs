mod common;
use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};
use redb::{ReadableDatabase, TableDefinition};

#[test]
fn time_columns_keys_comparisons_and_rollback() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE t(id TIME(3) PRIMARY KEY, val TIME(6) UNIQUE)",
    );
    sql(
        &mut session,
        "INSERT INTO t VALUES('-12:34:56.9995','1 02:03:04.12'),('00:00:01',112233.4445)",
    );
    assert_eq!(
        sql(&mut session, "SELECT id FROM t ORDER BY id").rows,
        vec![
            vec![Cell::Time(-45_297_000_000)],
            vec![Cell::Time(1_000_000)]
        ]
    );
    assert_eq!(
        sql(&mut session, "SELECT id FROM t WHERE id < 0").rows,
        vec![vec![Cell::Time(-45_297_000_000)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT MIN(val),MAX(val) FROM t").rows,
        vec![vec![Cell::Time(40_953_444_500), Cell::Time(93_784_120_000)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT val,COUNT(*) FROM t GROUP BY val ORDER BY val"
        )
        .rows
        .len(),
        2
    );
    assert!(
        session
            .execute("INSERT INTO t VALUES('-12:34:57.0001',NULL)", &[], false)
            .is_err()
    );
    assert!(
        session
            .execute("INSERT INTO t VALUES('12:60:00',NULL)", &[], false)
            .is_err()
    );
    assert!(
        session
            .execute(
                "INSERT INTO t VALUES('02:00:00','26:03:04.120')",
                &[],
                false
            )
            .is_err()
    );
    sql(&mut session, "BEGIN");
    sql(
        &mut session,
        "UPDATE t SET id='02:00:00',val='-00:00:00.125' WHERE id='00:00:01'",
    );
    sql(&mut session, "ROLLBACK");
    assert_eq!(
        sql(&mut session, "SELECT id,val FROM t ORDER BY id").rows,
        vec![
            vec![Cell::Time(-45_297_000_000), Cell::Time(93_784_120_000)],
            vec![Cell::Time(1_000_000), Cell::Time(40_953_444_500)],
        ]
    );
    sql(
        &mut session,
        "ALTER TABLE t ADD COLUMN extra TIME(2) DEFAULT '01:02:03.445'",
    );
    assert_eq!(
        sql(&mut session, "SELECT extra FROM t ORDER BY id").rows,
        vec![
            vec![Cell::Time(3_723_450_000)],
            vec![Cell::Time(3_723_450_000)]
        ]
    );
    drop(session);
    fixture.engine.take();
    let engine = Engine::open(&fixture.path).unwrap();
    let mut session = engine.session();
    assert_eq!(
        sql(&mut session, "SELECT id FROM t ORDER BY id").rows,
        vec![
            vec![Cell::Time(-45_297_000_000)],
            vec![Cell::Time(1_000_000)]
        ]
    );
}

#[test]
fn time_bounds_and_failed_or_noop_ddl() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE existing(id INT)");
    sql(&mut session, "CREATE TABLE IF NOT EXISTS existing(t TIME)");
    for statement in [
        "ALTER TABLE existing ADD COLUMN id TIME(3)",
        "CREATE TABLE invalid(t TIME(7))",
        "CREATE TABLE invalid(t TIME DEFAULT '12:60:00')",
    ] {
        assert!(
            session.execute(statement, &[], false).is_err(),
            "{statement}"
        );
    }
    drop(session);
    fixture.engine.take();
    {
        let db = redb::Database::open(fixture.path.join("mors.redb")).unwrap();
        let tx = db.begin_read().unwrap();
        let format = tx
            .open_table(TableDefinition::<&str, u64>::new("format"))
            .unwrap();
        assert_eq!(format.get("version").unwrap().unwrap().value(), 67);
    }
    let engine = Engine::open(&fixture.path).unwrap();
    let mut session = engine.session();
    sql(&mut session, "CREATE TABLE bounds(t TIME(6) PRIMARY KEY)");
    sql(
        &mut session,
        "INSERT INTO bounds VALUES('-2562047787:59:59.999999'),('2562047787:59:59.999999')",
    );
    let values = sql(&mut session, "SELECT t FROM bounds ORDER BY t").rows;
    assert_eq!(
        values,
        vec![
            vec![Cell::Time(-9_223_372_036_799_999_999)],
            vec![Cell::Time(9_223_372_036_799_999_999)],
        ]
    );
    for statement in [
        "INSERT INTO bounds VALUES('2562047788:00:00')",
        "INSERT INTO bounds VALUES('-2562047787:59:59.9999995')",
    ] {
        assert!(
            session.execute(statement, &[], false).is_err(),
            "{statement}"
        );
    }
    assert_eq!(
        sql(&mut session, "SELECT t FROM bounds ORDER BY t").rows,
        values
    );
}

#[test]
fn time_column_format_gate() {
    for statement in [
        "CREATE TABLE times(t TIME(3))",
        "ALTER TABLE existing ADD COLUMN t TIME(3)",
        "CREATE VIEW times AS SELECT CAST('01:02:03' AS TIME(3)) AS t FROM existing",
    ] {
        let mut fixture = Fixture::new();
        let mut session = fixture.session();
        sql(&mut session, "CREATE TABLE existing(id INT)");
        sql(&mut session, statement);
        drop(session);
        fixture.engine.take();
        {
            let db = redb::Database::open(fixture.path.join("mors.redb")).unwrap();
            let tx = db.begin_read().unwrap();
            let format = tx
                .open_table(TableDefinition::<&str, u64>::new("format"))
                .unwrap();
            assert_eq!(
                format.get("version").unwrap().unwrap().value(),
                67,
                "{statement}"
            );
        }
        let engine = Engine::open(&fixture.path).unwrap();
        let mut session = engine.session();
        let query = if statement.starts_with("ALTER TABLE") {
            "SELECT t FROM existing"
        } else {
            "SELECT t FROM times"
        };
        assert_eq!(sql(&mut session, query).columns[0].kind, "time");
    }
}

#[test]
#[ignore = "requires MORS_TIME_OLD_BINARY pointing at the v59 reader"]
fn v59_reader_refuses_time_columns_and_views() {
    for statement in [
        "CREATE TABLE times(t TIME(3))",
        "ALTER TABLE existing ADD COLUMN t TIME(3)",
        "CREATE VIEW times AS SELECT CAST('01:02:03' AS TIME(3)) AS t FROM existing",
    ] {
        let mut fixture = Fixture::new();
        let mut session = fixture.session();
        sql(&mut session, "CREATE TABLE existing(id INT)");
        sql(&mut session, statement);
        drop(session);
        fixture.engine.take();
        let output = std::process::Command::new(std::env::var("MORS_TIME_OLD_BINARY").unwrap())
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
