mod common;
use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};

#[test]
fn group_concat_aggregates_rows_nulls_distinct_tuples_and_nested_expansion() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE c(g INT, a VARCHAR(10), b VARCHAR(10))",
    );
    assert_eq!(
        sql(&mut session, "SELECT GROUP_CONCAT(a,b) FROM c").rows,
        vec![vec![Cell::Null]]
    );
    sql(
        &mut session,
        "INSERT INTO c VALUES (1,'a','bc'),(1,'ab','c'),(1,'a','bc'),(1,NULL,'x'),(2,NULL,NULL),(3,'',''),(3,'','')",
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT g,GROUP_CONCAT(DISTINCT a,b SEPARATOR '|') FROM c GROUP BY g ORDER BY g"
        )
        .rows,
        vec![
            vec![Cell::Int(1), Cell::Text("abc|abc".into())],
            vec![Cell::Int(2), Cell::Null],
            vec![Cell::Int(3), Cell::Text("".into())]
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT REPEAT(GROUP_CONCAT('a','b'),2),GROUP_CONCAT(1.20),GROUP_CONCAT(NULL)"
        )
        .rows,
        vec![vec![
            Cell::Text("abab".into()),
            Cell::Text("1.20".into()),
            Cell::Null
        ]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT GROUP_CONCAT(a SEPARATOR ':') FROM c WHERE g=3"
        )
        .rows,
        vec![vec![Cell::Text(":".into())]]
    );
    for text in [
        "SELECT GROUP_CONCAT(a ORDER BY a) FROM c",
        "SELECT GROUP_CONCAT(*) FROM c",
        "SELECT GROUP_CONCAT(MAX(a)) FROM c",
        "CREATE VIEW cv AS SELECT GROUP_CONCAT(a) AS x FROM c",
    ] {
        assert!(
            session.execute(text, &[], false).is_err(),
            "accepted {text}"
        );
    }
    assert!(
        session
            .execute(
                "SELECT GROUP_CONCAT(REPEAT('a',60000)) FROM generate_series(1,80) g",
                &[],
                false
            )
            .is_err()
    );
    assert!(
        session
            .execute(
                "SELECT GROUP_CONCAT(CONCAT(REPEAT('a',65535),'b'))",
                &[],
                false
            )
            .is_err()
    );
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM c").rows,
        vec![vec![Cell::Int(7)]]
    );
}

#[test]
fn numeric_aggregates_bind_types_and_handle_empty_groups_and_distinct() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE n(g INT, i INT, u INT UNSIGNED, f DOUBLE, d DECIMAL(10,2))",
    );
    let empty = sql(
        &mut session,
        "SELECT SUM(i), AVG(i), SUM(u), AVG(u), SUM(f), AVG(f), SUM(d), AVG(d) FROM n",
    );
    assert_eq!(empty.rows, vec![vec![Cell::Null; 8]]);
    assert_eq!(
        empty
            .columns
            .iter()
            .map(|c| c.kind.as_str())
            .collect::<Vec<_>>(),
        vec![
            "int", "float", "uint64", "float", "float", "float", "decimal", "decimal"
        ]
    );
    assert_eq!(
        (empty.columns[6].length, empty.columns[6].scale),
        (Some(38), Some(2))
    );
    assert_eq!(
        (empty.columns[7].length, empty.columns[7].scale),
        (Some(38), Some(8))
    );
    let nulls = sql(
        &mut session,
        "SELECT SUM(NULL), AVG(NULL), SUM(1.2), AVG(1.2)",
    );
    assert_eq!(
        nulls.rows,
        vec![vec![
            Cell::Null,
            Cell::Null,
            Cell::Decimal("1.2".into()),
            Cell::Decimal("1.2000000".into())
        ]]
    );
    assert_eq!(nulls.columns[0].kind, "int");
    assert_eq!(nulls.columns[1].kind, "float");
    assert_eq!(nulls.columns[0].name, "SUM(null)");
    assert_eq!(nulls.columns[1].name, "AVG(null)");
    sql(
        &mut session,
        "INSERT INTO n VALUES (1,1,1,1.25,0.01),(1,2,2,2.25,0.02),(1,2,2,2.25,0.02),(2,NULL,NULL,NULL,NULL)",
    );
    let result = sql(
        &mut session,
        "SELECT g,SUM(i),AVG(i),SUM(DISTINCT u),AVG(DISTINCT u),SUM(f),AVG(f),SUM(d),AVG(d) FROM n GROUP BY g HAVING COUNT(*)>0 ORDER BY g",
    );
    assert_eq!(result.columns[3].name, "SUM(distinct u)");
    assert_eq!(
        result.rows,
        vec![
            vec![
                Cell::Int(1),
                Cell::Int(5),
                Cell::Float(5.0 / 3.0),
                Cell::UInt(3),
                Cell::Float(1.5),
                Cell::Float(5.75),
                Cell::Float(5.75 / 3.0),
                Cell::Decimal("0.05".into()),
                Cell::Decimal("0.01666667".into())
            ],
            vec![
                Cell::Int(2),
                Cell::Null,
                Cell::Null,
                Cell::Null,
                Cell::Null,
                Cell::Null,
                Cell::Null,
                Cell::Null,
                Cell::Null
            ],
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT SUM(i+1),AVG(i) FROM n HAVING AVG(i)>1"
        )
        .rows,
        vec![vec![Cell::Int(8), Cell::Float(5.0 / 3.0)]]
    );
    assert_eq!(
        session
            .execute("SELECT SUM(i),AVG(i) FROM n WHERE i>?", &[], true)
            .unwrap()
            .columns
            .len(),
        2
    );
    assert_eq!(
        session
            .execute(
                "SELECT SUM(i),AVG(i) FROM n WHERE i>?",
                &[Cell::Int(1)],
                false
            )
            .unwrap()
            .rows,
        vec![vec![Cell::Int(4), Cell::Float(2.0)]]
    );
}

#[test]
fn numeric_aggregates_reject_overflow_invalid_types_and_persisted_views() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE lim(i BIGINT, u BIGINT UNSIGNED, d DECIMAL(38,0), s VARCHAR(10), b BOOL)",
    );
    for text in [
        "SELECT SUM(s) FROM lim",
        "SELECT AVG(b) FROM lim",
        "SELECT SUM(true)",
        "SELECT AVG(1=1)",
        "SELECT SUM(*) FROM lim",
        "SELECT SUM(AVG(i)) FROM lim",
        "CREATE VIEW v AS SELECT SUM(i) AS s FROM lim",
    ] {
        assert!(
            session.execute(text, &[], false).is_err(),
            "accepted {text}"
        );
    }
    sql(
        &mut session,
        "INSERT INTO lim VALUES (9223372036854775807,18446744073709551615,99999999999999999999999999999999999999,'a',true),(1,1,1,'b',false)",
    );
    for text in [
        "SELECT SUM(i) FROM lim",
        "SELECT AVG(i) FROM lim",
        "SELECT SUM(u) FROM lim",
        "SELECT AVG(u) FROM lim",
        "SELECT SUM(d) FROM lim",
    ] {
        assert!(
            session.execute(text, &[], false).is_err(),
            "overflow accepted: {text}"
        );
    }
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM lim").rows,
        vec![vec![Cell::Int(2)]]
    );
}

#[test]
fn empty_null_filtered_and_distinct_aggregates() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE t (a BIGINT, s TEXT)");
    assert_eq!(
        sql(
            &mut session,
            "SELECT count(*), count(a), min(a), max(s) FROM t"
        )
        .rows,
        vec![vec![Cell::Int(0), Cell::Int(0), Cell::Null, Cell::Null]]
    );
    assert_eq!(
        sql(&mut session, "SELECT count(NULL), count(1), min(2)").rows,
        vec![vec![Cell::Int(0), Cell::Int(1), Cell::Int(2)]]
    );
    sql(
        &mut session,
        "INSERT INTO t VALUES (1, 'b'), (1, 'a'), (2, NULL), (NULL, 'c')",
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT count(*), count(a), count(DISTINCT a), min(a), max(a), min(s), max(s) FROM t"
        )
        .rows,
        vec![vec![
            Cell::Int(4),
            Cell::Int(3),
            Cell::Int(2),
            Cell::Int(1),
            Cell::Int(2),
            Cell::Text("a".into()),
            Cell::Text("c".into())
        ]]
    );
    assert_eq!(
        sql(&mut session, "SELECT count(*) FROM t WHERE a = 9").rows,
        vec![vec![Cell::Int(0)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT count(*) FROM t WHERE a = 1").rows,
        vec![vec![Cell::Int(2)]]
    );
    assert!(
        sql(&mut session, "SELECT count(*) FROM t LIMIT 0")
            .rows
            .is_empty()
    );
}

#[test]
fn grouping_having_expressions_and_ordering_share_the_scalar_path() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE t (g BIGINT, a BIGINT)");
    assert!(
        sql(&mut session, "SELECT g, count(*) FROM t GROUP BY g")
            .rows
            .is_empty()
    );
    sql(
        &mut session,
        "INSERT INTO t VALUES (1, 5), (1, 5), (1, NULL), (2, 8), (NULL, 9), (NULL, 4)",
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT g, count(*) FROM t GROUP BY g ORDER BY 2 DESC LIMIT 1"
        )
        .rows,
        vec![vec![Cell::Int(1), Cell::Int(3)]]
    );
    assert_eq!(sql(&mut session, "SELECT g, count(DISTINCT a) AS n, max(a) - min(a) AS spread FROM t GROUP BY g HAVING count(*) > 1 ORDER BY n DESC, spread DESC").rows,
        vec![vec![Cell::Null, Cell::Int(2), Cell::Int(5)], vec![Cell::Int(1), Cell::Int(1), Cell::Int(0)]]);
    assert_eq!(
        sql(
            &mut session,
            "SELECT g + 1 AS x, count(*) FROM t GROUP BY x ORDER BY x"
        )
        .rows,
        vec![
            vec![Cell::Null, Cell::Int(2)],
            vec![Cell::Int(2), Cell::Int(3)],
            vec![Cell::Int(3), Cell::Int(1)]
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT g, count(*) FROM t GROUP BY 1 ORDER BY g DESC LIMIT 1"
        )
        .rows,
        vec![vec![Cell::Int(2), Cell::Int(1)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT g FROM t GROUP BY g ORDER BY g").rows,
        vec![vec![Cell::Null], vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );
    assert!(
        sql(&mut session, "SELECT count(*) FROM t HAVING count(*) < 1")
            .rows
            .is_empty()
    );
}

#[test]
fn having_and_order_by_share_select_alias_binding() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE t (a BIGINT, b BIGINT, c BIGINT)",
    );
    sql(&mut session, "INSERT INTO t (a,b) VALUES (1,2),(1,3),(2,5)");
    assert_eq!(
        sql(
            &mut session,
            "SELECT a, SUM(b) AS total, COUNT(*) AS n FROM t GROUP BY a HAVING total > 4 AND n > 1 ORDER BY a+total+n",
        )
        .rows,
        vec![vec![Cell::Int(1), Cell::Int(5), Cell::Int(2)]]
    );
    let reply = sql(
        &mut session,
        "SELECT a,0.1*0+1 AS r2,SUM(1) AS r1 FROM t WHERE a=1 GROUP BY a HAVING r1>1 AND r2=1 ORDER BY a+r2+r1",
    );
    assert_eq!(reply.rows.len(), 1);
    assert_eq!(reply.rows[0][0], Cell::Int(1));
    assert_eq!(reply.rows[0][2], Cell::Int(2));
    assert_eq!(
        sql(
            &mut session,
            "SELECT SUM(a)*SUM(b) AS d FROM t WHERE a=1 GROUP BY c HAVING d > 0",
        )
        .rows,
        vec![vec![Cell::Int(10)]]
    );
    let query = "SELECT a,SUM(b) AS total FROM t GROUP BY a HAVING total > ? ORDER BY a+total";
    assert_eq!(session.execute(query, &[], true).unwrap().columns.len(), 2);
    assert_eq!(
        session.execute(query, &[Cell::Int(4)], false).unwrap().rows,
        vec![
            vec![Cell::Int(1), Cell::Int(5)],
            vec![Cell::Int(2), Cell::Int(5)]
        ]
    );
    sql(&mut session, "CREATE TABLE s (b BIGINT, x BIGINT)");
    sql(&mut session, "INSERT INTO s VALUES (1,100),(2,1),(2,1)");
    assert_eq!(
        sql(
            &mut session,
            "SELECT b AS x,SUM(x) AS total FROM s GROUP BY b ORDER BY total+x",
        )
        .rows,
        vec![
            vec![Cell::Int(2), Cell::Int(2)],
            vec![Cell::Int(1), Cell::Int(100)]
        ]
    );
    let error = session
        .execute(
            "SELECT b AS a,SUM(a) FROM t GROUP BY b HAVING a=1",
            &[],
            false,
        )
        .unwrap_err();
    assert!(error.message.contains("t.a"), "{}", error.message);
    let error = session
        .execute(
            "SELECT a AS x,SUM(b) AS x FROM t GROUP BY a ORDER BY x",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!(error.code, 20301);
    assert_eq!(
        error.message,
        "invalid input: Column 'x' in order clause is ambiguous"
    );
}

#[test]
fn prepare_parameters_and_invalid_shapes_bind_even_for_empty_input() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE t (a BIGINT)");
    let prepared = session
        .execute("SELECT count(?) AS n FROM t WHERE a > ?", &[], true)
        .unwrap();
    assert_eq!(prepared.parameters, 2);
    assert_eq!(prepared.columns[0].kind, "int");
    sql(&mut session, "INSERT INTO t VALUES (1), (2), (NULL)");
    assert_eq!(
        session
            .execute(
                "SELECT count(?) FROM t WHERE a > ?",
                &[Cell::Int(5), Cell::Int(1)],
                false
            )
            .unwrap()
            .rows,
        vec![vec![Cell::Int(1)]]
    );
    for text in [
        "SELECT a, count(*) FROM t",
        "SELECT count(a, a) FROM t",
        "SELECT min(*) FROM t",
        "SELECT count(DISTINCT *) FROM t",
        "SELECT count(count(a)) FROM t",
        "SELECT count(*) FROM t WHERE count(*) > 0",
        "SELECT count(*) OVER () FROM t",
        "SELECT a FROM t GROUP BY count(*)",
        "SELECT count(*) FILTER (WHERE a > 0) FROM t",
        "SELECT __mors_group_0, count(*) FROM t",
        "SELECT count(*) FROM t ORDER BY a LIMIT 0",
        "SELECT count(ALL *) FROM t",
    ] {
        assert!(
            session.execute(text, &[], false).is_err(),
            "accepted {text}"
        );
        assert!(session.execute(text, &[], true).is_err(), "prepared {text}");
    }
    for text in [
        "SELECT a, count(*) FROM t GROUP BY ?",
        "SELECT count(*) FROM t ORDER BY ?",
    ] {
        assert!(session.execute(text, &[], true).is_err());
        assert!(session.execute(text, &[Cell::Int(1)], false).is_err());
    }
    for text in [
        "CREATE VIEW v AS SELECT a FROM t GROUP BY a",
        "CREATE VIEW v AS SELECT count(*) AS n FROM t",
    ] {
        assert!(session.execute(text, &[], false).is_err());
    }
}

#[test]
fn grouping_float_zero_and_transaction_restart_visibility() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE t (g DOUBLE)");
    sql(
        &mut session,
        "INSERT INTO t VALUES (0.0), (-0.0), (1.0), (NULL)",
    );
    assert_eq!(
        sql(&mut session, "SELECT count(DISTINCT g) FROM t").rows,
        vec![vec![Cell::Int(2)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT count(*) AS n FROM t GROUP BY g ORDER BY n DESC"
        )
        .rows,
        vec![vec![Cell::Int(2)], vec![Cell::Int(1)], vec![Cell::Int(1)]]
    );
    sql(&mut session, "BEGIN");
    sql(&mut session, "INSERT INTO t VALUES (5.0)");
    assert_eq!(
        sql(&mut session, "SELECT count(*) FROM t").rows,
        vec![vec![Cell::Int(5)]]
    );
    sql(&mut session, "ROLLBACK");
    assert_eq!(
        sql(&mut session, "SELECT count(*) FROM t").rows,
        vec![vec![Cell::Int(4)]]
    );
    drop(session);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    assert_eq!(
        sql(&mut fixture.session(), "SELECT count(*) FROM t").rows,
        vec![vec![Cell::Int(4)]]
    );
}

#[test]
fn aggregation_obeys_table_and_view_authorization_and_revocation() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = fixture.session();
    for statement in [
        "CREATE DATABASE d",
        "CREATE TABLE d.t (id BIGINT)",
        "INSERT INTO d.t VALUES (4), (8)",
        "CREATE VIEW d.v AS SELECT id FROM d.t",
        "CREATE ROLE reader",
        "CREATE USER actor IDENTIFIED BY 'synthetic' DEFAULT ROLE reader",
    ] {
        sql(&mut admin, statement);
    }
    let identity = engine
        .internal_account_user("sys", "actor", None)
        .unwrap()
        .unwrap();
    let mut actor = engine.session_for_user(identity.session).unwrap();
    assert!(
        actor
            .execute("SELECT count(*) FROM d.t", &[], false)
            .is_err()
    );
    assert!(
        actor
            .execute("SELECT count(*) FROM d.t", &[], true)
            .is_err()
    );
    sql(&mut admin, "GRANT SELECT ON TABLE d.t TO reader");
    assert_eq!(
        sql(&mut actor, "SELECT count(*) FROM d.t").rows,
        vec![vec![Cell::Int(2)]]
    );
    assert!(
        actor
            .execute("SELECT count(*) FROM d.v", &[], false)
            .is_err()
    );
    sql(&mut admin, "GRANT SELECT ON VIEW d.v TO reader");
    assert_eq!(
        sql(&mut actor, "SELECT count(*), min(id) FROM d.v").rows,
        vec![vec![Cell::Int(2), Cell::Int(4)]]
    );
    sql(&mut admin, "REVOKE SELECT ON VIEW d.v FROM reader");
    assert!(
        actor
            .execute("SELECT count(*) FROM d.v", &[], false)
            .is_err()
    );
    sql(&mut admin, "REVOKE SELECT ON TABLE d.t FROM reader");
    assert!(
        actor
            .execute("SELECT count(*) FROM d.t", &[], false)
            .is_err()
    );
}

#[test]
fn group_names_are_case_insensitive_and_respect_parentheses() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE t (a BIGINT)");
    sql(&mut session, "INSERT INTO t VALUES (1), (1), (2)");
    assert_eq!(
        sql(
            &mut session,
            "SELECT A, count(*) FROM t GROUP BY (`a`) ORDER BY A"
        )
        .rows,
        vec![
            vec![Cell::Int(1), Cell::Int(2)],
            vec![Cell::Int(2), Cell::Int(1)]
        ]
    );
}

#[test]
fn aggregation_rejects_state_budget_and_remains_usable() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE t (s TEXT)");
    // DISTINCT state owns one copy of each key; storage input stays under its scan budget.
    for i in 0..70 {
        sql(
            &mut session,
            &format!("INSERT INTO t VALUES ('{i}{}')", "x".repeat(62_000)),
        );
    }
    assert_eq!(
        session
            .execute("SELECT count(DISTINCT s) FROM t", &[], false)
            .unwrap_err()
            .code,
        1037
    );
    assert_eq!(
        sql(&mut session, "SELECT count(*) FROM t").rows,
        vec![vec![Cell::Int(70)]]
    );
    use std::sync::atomic::Ordering;
    session.cancel.store(true, Ordering::Release);
    assert_eq!(
        session
            .execute("SELECT count(*) FROM t", &[], false)
            .unwrap_err()
            .code,
        1317
    );
    session.cancel.store(false, Ordering::Release);
    assert_eq!(
        sql(&mut session, "SELECT count(*) FROM t").rows,
        vec![vec![Cell::Int(70)]]
    );
}
