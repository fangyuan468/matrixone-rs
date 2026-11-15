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
fn date_noop_or_failed_ddl_does_not_upgrade_format() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE existing(id INT)");
    sql(&mut session, "CREATE TABLE IF NOT EXISTS existing(d DATE)");
    assert!(
        session
            .execute("ALTER TABLE existing ADD COLUMN id DATE", &[], false)
            .is_err()
    );
    assert!(
        session
            .execute(
                "CREATE TABLE invalid(d DATE DEFAULT 'not-a-date')",
                &[],
                false
            )
            .is_err()
    );
    drop(session);
    assert_eq!(version(&mut fixture), 67);
}

#[test]
#[ignore = "requires MORS_OLD_BINARY pointing at the v50 reader"]
fn v50_reader_refuses_date_table_column_and_view() {
    for statement in [
        "CREATE TABLE dates(d DATE)",
        "ALTER TABLE existing ADD COLUMN d DATE",
        "CREATE VIEW dates AS SELECT CAST('2024-02-29' AS DATE) AS d FROM existing",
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
