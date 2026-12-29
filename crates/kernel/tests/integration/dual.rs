use crate::common::{Fixture, sql};
use mors_kernel::engine::Cell;

#[test]
fn dual_is_one_columnless_row_even_when_a_same_named_table_exists() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE DATABASE d");
    sql(&mut s, "USE d");
    sql(&mut s, "CREATE TABLE `dual`(n INT)");
    sql(&mut s, "INSERT INTO `dual` VALUES(7),(8)");
    for source in ["dual", "DUAL", "`dual`", "`DuAl` AS x"] {
        let reply = sql(
            &mut s,
            &format!(
                "SELECT STARTSWITH('你好','你'),ENDSWITH(X'ff00',X'00'),RIGHT('你好',1),NULL FROM {source}"
            ),
        );
        assert_eq!(
            reply.rows,
            vec![vec![
                Cell::Int(1),
                Cell::Int(1),
                Cell::Text("好".into()),
                Cell::Null
            ]]
        );
        assert_eq!(reply.columns[0].kind, "boolean");
        assert_eq!(reply.columns[2].kind, "varchar");
        assert_eq!(
            sql(&mut s, &format!("SELECT COUNT(*) FROM {source}")).rows,
            vec![vec![Cell::Int(1)]]
        );
        assert!(
            sql(&mut s, &format!("SELECT 1 FROM {source} WHERE NULL"))
                .rows
                .is_empty()
        );
        assert!(
            sql(&mut s, &format!("SELECT 1 FROM {source} LIMIT 0"))
                .rows
                .is_empty()
        );
    }
    assert_eq!(
        sql(&mut s, "SELECT n FROM d.`dual` ORDER BY n").rows,
        vec![vec![Cell::Int(7)], vec![Cell::Int(8)]]
    );
    for query in [
        "SELECT * FROM dual",
        "SELECT n FROM dual",
        "SELECT n FROM dual WHERE FALSE",
        "SELECT dual.n FROM dual",
    ] {
        assert!(s.execute(query, &[], false).is_err(), "{query}");
    }
}

#[test]
fn dual_composes_with_parameters_subqueries_and_insert_select() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    let query = "SELECT ENDSWITH(?,?) AS suffix FROM dual WHERE ?=1";
    assert_eq!(s.execute(query, &[], true).unwrap().parameters, 3);
    let params = [
        Cell::Text("你好".into()),
        Cell::Text("好".into()),
        Cell::Int(1),
    ];
    let result = s.execute(query, &params, false).unwrap();
    assert_eq!(result.rows, vec![vec![Cell::Int(1)]]);
    assert_eq!(result.columns[0].name, "suffix");
    assert_eq!(result.columns[0].kind, "boolean");
    assert_eq!(sql(&mut s, "SELECT (SELECT RIGHT('你好',1) FROM dual),EXISTS(SELECT 1 FROM dual WHERE FALSE) FROM dual").rows, vec![vec![Cell::Text("好".into()), Cell::Int(0)]]);
    assert_eq!(
        sql(&mut s, "SELECT x.n FROM (SELECT 9 AS n FROM dual) x").rows,
        vec![vec![Cell::Int(9)]]
    );
    sql(&mut s, "CREATE TABLE target(n INT)");
    sql(&mut s, "BEGIN");
    sql(&mut s, "INSERT INTO target SELECT 3 FROM dual");
    sql(&mut s, "ROLLBACK");
    assert!(sql(&mut s, "SELECT n FROM target").rows.is_empty());
    sql(&mut s, "INSERT INTO target SELECT 4 FROM dual");
    assert_eq!(
        sql(&mut s, "SELECT n FROM target").rows,
        vec![vec![Cell::Int(4)]]
    );
    sql(
        &mut s,
        "PREPARE suffix FROM 'SELECT ENDSWITH(?,?) FROM dual'",
    );
    sql(&mut s, "SET @a='你好',@b='好'");
    assert_eq!(
        sql(&mut s, "EXECUTE suffix USING @a,@b").rows,
        vec![vec![Cell::Int(1)]]
    );
}

#[test]
fn dual_never_discards_unsupported_sources_or_persists_new_semantics() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE TABLE t(n INT)");
    assert!(
        sql(&mut s, "SELECT 1 FROM dual LIMIT 1 OFFSET 1")
            .rows
            .is_empty()
    );
    crate::common::check_view(&mut s, "CREATE VIEW v AS SELECT 1 FROM dual");
    for query in [
        "SELECT 1 FROM dual,t",
        "SELECT 1 FROM t CROSS JOIN dual",
        "SELECT 1 FROM dual JOIN t ON TRUE",
        "SELECT 1 FROM dual USE INDEX (i)",
        "SELECT 1 FROM dual AS x(n)",
        "SELECT 1 FROM dual()",
    ] {
        assert!(s.execute(query, &[], false).is_err(), "{query}");
        assert!(s.execute(query, &[], true).is_err(), "prepare: {query}");
    }
    assert!(s.execute("SELECT * FROM v", &[], false).is_err());
}

#[test]
fn qualified_dual_still_requires_real_table_privileges() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = fixture.session();
    for query in [
        "CREATE DATABASE d",
        "CREATE TABLE d.`dual`(n INT)",
        "INSERT INTO d.`dual` VALUES(7)",
        "CREATE ROLE reader",
        "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE reader",
    ] {
        sql(&mut admin, query);
    }
    let identity = engine
        .internal_account_user("sys", "u", None)
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(identity).unwrap();
    assert_eq!(
        sql(&mut user, "SELECT 1 FROM dual").rows,
        vec![vec![Cell::Int(1)]]
    );
    for prepare in [false, true] {
        assert!(
            user.execute("SELECT n FROM d.`dual`", &[], prepare)
                .is_err()
        );
    }
    sql(&mut admin, "GRANT SELECT ON TABLE d.dual TO reader");
    assert_eq!(
        sql(&mut user, "SELECT n FROM d.`dual`").rows,
        vec![vec![Cell::Int(7)]]
    );
    sql(&mut admin, "REVOKE SELECT ON TABLE d.dual FROM reader");
    assert!(user.execute("SELECT n FROM d.`dual`", &[], false).is_err());
    assert_eq!(
        sql(&mut user, "SELECT 1 FROM dual").rows,
        vec![vec![Cell::Int(1)]]
    );
}
