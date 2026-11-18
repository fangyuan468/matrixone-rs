mod common;
use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};
use redb::{ReadableDatabase, TableDefinition};

#[test]
fn unsigned_bigint_values_keys_groups_and_restart() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE u(id BIGINT UNSIGNED PRIMARY KEY, n BIGINT UNSIGNED DEFAULT 18446744073709551615)",
    );
    sql(
        &mut session,
        "INSERT INTO u(id) VALUES(0),(1),(9223372036854775807),(9223372036854775808),(18446744073709551615)",
    );
    let expected = [0, 1, i64::MAX as u64, 1 << 63, u64::MAX]
        .into_iter()
        .map(|v| vec![Cell::UInt(v)])
        .collect::<Vec<_>>();
    assert_eq!(
        sql(&mut session, "SELECT id FROM u ORDER BY id").rows,
        expected
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT n FROM u WHERE id=18446744073709551615"
        )
        .rows,
        vec![vec![Cell::UInt(u64::MAX)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT id FROM u WHERE id='9223372036854775808'"
        )
        .rows,
        vec![vec![Cell::UInt(1 << 63)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT MIN(id),MAX(id),COUNT(*) FROM u").rows,
        vec![vec![Cell::UInt(0), Cell::UInt(u64::MAX), Cell::Int(5)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT id,COUNT(*) FROM u GROUP BY id ORDER BY id"
        )
        .rows
        .len(),
        5
    );
    for statement in [
        "INSERT INTO u(id) VALUES(-1)",
        "INSERT INTO u(id) VALUES(18446744073709551616)",
        "INSERT INTO u(id) VALUES(18446744073709551615)",
    ] {
        assert!(
            session.execute(statement, &[], false).is_err(),
            "{statement}"
        );
    }
    sql(
        &mut session,
        "UPDATE u SET n=18446744073709551614 WHERE id=18446744073709551615",
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT n FROM u WHERE id=18446744073709551615"
        )
        .rows,
        vec![vec![Cell::UInt(u64::MAX - 1)]]
    );
    sql(&mut session, "CREATE TABLE old(id INT PRIMARY KEY)");
    sql(&mut session, "INSERT INTO old VALUES(3)");
    sql(
        &mut session,
        "ALTER TABLE old ADD COLUMN n BIGINT UNSIGNED DEFAULT 18446744073709551615",
    );
    sql(&mut session, "CREATE VIEW v AS SELECT n FROM old");
    drop(session);
    fixture.engine.take();
    let db = redb::Database::open(fixture.path.join("mors.redb")).unwrap();
    let tx = db.begin_read().unwrap();
    let format = tx
        .open_table(TableDefinition::<&str, u64>::new("format"))
        .unwrap();
    assert_eq!(format.get("version").unwrap().unwrap().value(), 67);
    drop((format, tx, db));
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    assert_eq!(
        sql(&mut session, "SELECT id FROM u ORDER BY id").rows,
        expected
    );
    assert_eq!(
        sql(&mut session, "SELECT n FROM v").rows,
        vec![vec![Cell::UInt(u64::MAX)]]
    );
    sql(&mut session, "DELETE FROM u WHERE id=18446744073709551615");
    assert_eq!(
        sql(
            &mut session,
            "SELECT id FROM u WHERE id=18446744073709551615"
        )
        .rows
        .len(),
        0
    );
}

#[test]
fn unsigned_sequence_maximum_and_exhaustion_survive_restart() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE seq(id BIGINT UNSIGNED AUTO_INCREMENT PRIMARY KEY)",
    );
    sql(&mut session, "INSERT INTO seq VALUES(18446744073709551614)");
    assert_eq!(
        sql(&mut session, "INSERT INTO seq VALUES(NULL)").insert_id,
        u64::MAX
    );
    assert!(
        session
            .execute("INSERT INTO seq VALUES(NULL)", &[], false)
            .is_err()
    );
    assert_eq!(
        sql(&mut session, "SELECT last_insert_id()").rows,
        vec![vec![Cell::UInt(u64::MAX)]]
    );
    drop(session);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    assert_eq!(
        sql(&mut session, "SELECT id FROM seq ORDER BY id").rows,
        vec![vec![Cell::UInt(u64::MAX - 1)], vec![Cell::UInt(u64::MAX)]]
    );
    assert!(
        session
            .execute("INSERT INTO seq VALUES(NULL)", &[], false)
            .is_err()
    );
}

#[test]
fn failed_unsigned_ddl_does_not_upgrade() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE t(id INT)");
    sql(
        &mut session,
        "CREATE TABLE IF NOT EXISTS t(n BIGINT UNSIGNED)",
    );
    assert!(
        session
            .execute("ALTER TABLE t ADD COLUMN id BIGINT UNSIGNED", &[], false)
            .is_err()
    );
    assert!(
        session
            .execute(
                "CREATE TABLE invalid(n BIGINT UNSIGNED DEFAULT -1)",
                &[],
                false
            )
            .is_err()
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
#[ignore = "requires MORS_OLD_BINARY pointing at the v55 reader"]
fn v55_reader_refuses_unsigned_table_column_and_view() {
    for statement in [
        "CREATE TABLE valueset(n BIGINT UNSIGNED)",
        "ALTER TABLE existing ADD COLUMN n BIGINT UNSIGNED",
        "CREATE VIEW valueset AS SELECT 18446744073709551615 AS n",
    ] {
        let mut fixture = Fixture::new();
        let mut session = fixture.session();
        sql(&mut session, "CREATE TABLE existing(id INT)");
        sql(&mut session, statement);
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
        assert!(!output.status.success(), "{statement}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("unsupported storage format"),
            "{statement}: {:?}",
            output
        );
    }
}
