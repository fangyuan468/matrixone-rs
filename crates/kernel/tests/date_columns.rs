mod common;
use common::{Fixture, sql};
use mors_kernel::engine::Cell;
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
fn aggregate_date_comparisons_preserve_interpreter_semantics() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE date_predicate(id INT,g INT,d DATE)",
    );
    sql(
        &mut session,
        "INSERT INTO date_predicate VALUES(1,1,'1998-08-10'),(2,1,'1998-08-11'),(3,2,'1998-08-12'),(4,1,NULL)",
    );
    for (op, reverse_op, count, sum) in [
        ("=", "=", 1, 2),
        ("<>", "<>", 2, 4),
        ("<", ">", 1, 1),
        ("<=", ">=", 2, 3),
        (">", "<", 1, 3),
        (">=", "<=", 2, 5),
    ] {
        for predicate in [
            format!("d {op} DATE '1998-08-11'"),
            format!("DATE '1998-08-11' {reverse_op} d"),
        ] {
            let query = format!("SELECT COUNT(*),SUM(id) FROM date_predicate WHERE {predicate}");
            assert_eq!(
                sql(&mut session, &query).rows,
                vec![vec![Cell::Int(count), Cell::Int(sum)]],
                "{predicate}"
            );
        }
    }
    for predicate in [
        "d <= DATE '1998-12-01' - INTERVAL '112' DAY",
        "DATE '1998-12-01' - INTERVAL '112' DAY >= d",
    ] {
        let query = format!(
            "SELECT g,COUNT(*),SUM(id) FROM date_predicate WHERE {predicate} GROUP BY g ORDER BY g"
        );
        assert_eq!(
            sql(&mut session, &query).rows,
            vec![vec![Cell::Int(1), Cell::Int(2), Cell::Int(3)]],
            "{predicate}"
        );
    }

    sql(&mut session, "CREATE TABLE empty_date_predicate(d DATE)");
    for table in ["date_predicate", "empty_date_predicate"] {
        let predicate = "d <= DATE '1998-02-30'";
        let direct = session.execute(
            &format!("SELECT d FROM {table} WHERE {predicate}"),
            &[],
            false,
        );
        let aggregate = session.execute(
            &format!("SELECT COUNT(*) FROM {table} WHERE {predicate}"),
            &[],
            false,
        );
        match direct {
            Ok(_) => assert_eq!(aggregate.unwrap().rows, vec![vec![Cell::Int(0)]], "{table}"),
            Err(expected) => assert_eq!(aggregate.unwrap_err().code, expected.code, "{table}"),
        }
    }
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
