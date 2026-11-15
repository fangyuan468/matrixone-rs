mod common;
use common::{Fixture, sql};
use redb::{ReadableDatabase, TableDefinition};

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
fn datetime_noop_or_failed_ddl_does_not_upgrade_format() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE existing(id INT)");
    sql(
        &mut session,
        "CREATE TABLE IF NOT EXISTS existing(d DATETIME(6))",
    );
    assert!(
        session
            .execute("ALTER TABLE existing ADD COLUMN id DATETIME(3)", &[], false)
            .is_err()
    );
    assert!(
        session
            .execute("CREATE TABLE invalid(d DATETIME(7))", &[], false)
            .is_err()
    );
    drop(session);
    assert_eq!(version(&mut fixture), 67);
}

#[test]
#[ignore = "requires MORS_OLD_BINARY pointing at the v51 reader"]
fn v51_reader_refuses_datetime_table_column_and_view() {
    for statement in [
        "CREATE TABLE times(d DATETIME(3))",
        "ALTER TABLE existing ADD COLUMN d DATETIME(3)",
        "CREATE VIEW times AS SELECT CAST('2024-02-29' AS DATETIME(3)) AS d FROM existing",
    ] {
        let mut fixture = Fixture::new();
        let mut session = fixture.session();
        sql(&mut session, "CREATE TABLE existing(id INT)");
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
