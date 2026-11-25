mod common;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};

#[test]
fn expression_headings_survive_reference_prepare_and_restart() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE t(id INT PRIMARY KEY, qty INT)",
        "INSERT INTO t VALUES (1, 3), (2, 4)",
        "CREATE VIEW totals AS SELECT SUM(qty), MAX(qty) + 1 FROM t",
        "CREATE VIEW joined AS SELECT t.qty + u.qty FROM t JOIN t u ON t.id = u.id",
        "CREATE TABLE quoted (`a``b` INT)",
        "INSERT INTO quoted VALUES (9)",
        "CREATE VIEW quoted_total AS SELECT SUM(`a``b`) FROM quoted",
    ] {
        sql(&mut session, statement);
    }
    for after_restart in [false, true] {
        if after_restart {
            drop(session);
            fixture.engine.take();
            fixture.engine = Some(Engine::open(&fixture.path).unwrap());
            session = fixture.session();
        }
        let direct = sql(&mut session, "SELECT SUM(qty), MAX(qty) + 1 FROM t");
        let all = sql(&mut session, "SELECT * FROM totals");
        assert_eq!(
            all.columns
                .iter()
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>(),
            ["sum(qty)", "max(qty) + 1"]
        );
        assert_eq!(all.rows, direct.rows);
        for (actual, expected) in all.columns.iter().zip(&direct.columns) {
            assert_eq!(
                (&actual.kind, actual.length, actual.scale),
                (&expected.kind, expected.length, expected.scale)
            );
        }
        let selected = sql(
            &mut session,
            "SELECT `sum(qty)`, `max(qty) + 1` FROM totals",
        );
        assert_eq!(selected.rows, all.rows);
        let prepared = session
            .execute("SELECT `sum(qty)`, `max(qty) + 1` FROM totals", &[], true)
            .unwrap();
        for (actual, expected) in prepared.columns.iter().zip(&all.columns) {
            assert_eq!(
                (&actual.name, &actual.kind, actual.length, actual.scale),
                (
                    &expected.name,
                    &expected.kind,
                    expected.length,
                    expected.scale
                )
            );
        }
        let join = sql(
            &mut session,
            "SELECT `t.qty + u.qty` FROM joined ORDER BY `t.qty + u.qty`",
        );
        assert_eq!(join.rows, vec![vec![Cell::Int(6)], vec![Cell::Int(8)]]);
        let quoted = sql(&mut session, "SELECT `sum(a``b)` FROM quoted_total");
        assert_eq!(quoted.columns[0].name, "sum(a`b)");
        assert_eq!(quoted.rows, vec![vec![Cell::Int(9)]]);
    }
}

#[test]
fn view_headings_keep_existing_name_constraints() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE t(qty INT)");
    for statement in [
        "CREATE VIEW duplicate AS SELECT SUM(qty), sum(qty) FROM t",
        "CREATE VIEW duplicate_alias AS SELECT SUM(qty) AS total, MAX(qty) AS TOTAL FROM t",
        "CREATE VIEW empty_heading AS SELECT SUM(qty), '' FROM t",
        "CREATE VIEW bad_alias AS SELECT SUM(qty) AS `bad alias` FROM t",
        "CREATE VIEW `bad name` AS SELECT SUM(qty) FROM t",
        "CREATE TABLE bad_column (`bad name` INT, bad-name INT)",
    ] {
        assert!(
            session.execute(statement, &[], false).is_err(),
            "{statement}"
        );
    }
    for prepare in [false, true] {
        assert!(
            session
                .execute(
                    "CREATE VIEW bad_prepared AS SELECT SUM(qty) AS `bad alias` FROM t",
                    &[],
                    prepare
                )
                .is_err()
        );
    }
    let max_column = "q".repeat(59);
    sql(
        &mut session,
        &format!("CREATE TABLE max_source ({max_column} INT)"),
    );
    sql(
        &mut session,
        &format!("CREATE VIEW max_heading AS SELECT SUM({max_column}) FROM max_source"),
    );
    assert_eq!(
        sql(&mut session, "SELECT * FROM max_heading").columns[0]
            .name
            .chars()
            .count(),
        64
    );
    let column = "q".repeat(60);
    sql(
        &mut session,
        &format!("CREATE TABLE long_source ({column} INT)"),
    );
    let too_long = format!("CREATE VIEW long_heading AS SELECT SUM({column}) FROM long_source");
    assert!(session.execute(&too_long, &[], false).is_err());
}
