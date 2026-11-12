mod common;

use common::{Fixture, sql};
use mors_kernel::engine::Cell;

#[test]
fn conditionals_select_a_branch_and_convert_its_value() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for (query, expected) in [
        ("SELECT CASE WHEN 1 THEN 11 ELSE 22 END AS x", Cell::Int(11)),
        ("SELECT CASE WHEN 0 THEN 11 END AS x", Cell::Null),
        (
            "SELECT CASE NULL WHEN NULL THEN 11 ELSE 22 END AS x",
            Cell::Int(22),
        ),
        (
            "SELECT CASE 'b' WHEN 'a' THEN 11 WHEN 'b' THEN 22 ELSE 33 END AS x",
            Cell::Int(22),
        ),
        ("SELECT IF(NULL,11,22) AS x", Cell::Int(22)),
        ("SELECT IF('1',11,22) AS x", Cell::Int(11)),
        ("SELECT IF(0.5,11,22) AS x", Cell::Int(11)),
        ("SELECT IF(0,'a',22) AS x", Cell::Text("22".into())),
        ("SELECT IFNULL(NULL,22) AS x", Cell::Int(22)),
        (
            "SELECT COALESCE(NULL,11,'second') AS x",
            Cell::Text("11".into()),
        ),
        ("SELECT COALESCE(NULL,NULL) AS x", Cell::Null),
        ("SELECT NULLIF(11,11) AS x", Cell::Null),
        ("SELECT NULLIF(11,NULL) AS x", Cell::Int(11)),
        ("SELECT NULLIF(TRUE,TRUE) AS x", Cell::Null),
        (
            "SELECT CASE TRUE WHEN TRUE THEN 11 ELSE 22 END AS x",
            Cell::Int(11),
        ),
        (
            "SELECT IF(1,COALESCE(NULL,IFNULL(NULL,3)),4) AS x",
            Cell::Int(3),
        ),
        ("SELECT IF(0,9223372036854775807+1,7) AS x", Cell::Int(7)),
        (
            "SELECT CASE WHEN 0 THEN 9223372036854775807+1 ELSE 7 END AS x",
            Cell::Int(7),
        ),
        (
            "SELECT COALESCE(7,9223372036854775807+1) AS x",
            Cell::Int(7),
        ),
    ] {
        assert_eq!(
            sql(&mut session, query).rows,
            vec![vec![expected]],
            "{query}"
        );
    }
    let error = session
        .execute("SELECT CASE WHEN NULL THEN 11 ELSE 22 END", &[], false)
        .unwrap_err();
    assert_eq!((error.code, error.state), (20203, "HY000"));
    assert_eq!(
        error.message,
        "invalid argument operator case, bad value [ANY BIGINT BIGINT]"
    );
    for query in [
        "SELECT CASE WHEN 1.5 THEN 1 ELSE 2 END",
        "SELECT CASE WHEN '1' THEN 1 ELSE 2 END",
        "SELECT IF(1,1,2.5)",
        "SELECT NULLIF('11',11)",
        "SELECT COALESCE()",
        "SELECT IFNULL(1)",
    ] {
        assert!(session.execute(query, &[], false).is_err(), "{query}");
    }
}

#[test]
fn conditional_result_types_are_bound_before_rows_are_read() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for query in [
        "SELECT IF(1,TRUE,FALSE) AS x",
        "SELECT COALESCE(NULL,TRUE,FALSE) AS x",
        "SELECT CASE WHEN 1 THEN TRUE ELSE FALSE END AS x",
        "SELECT IF(1,1=1,1=0) AS x",
        "SELECT CASE WHEN 1 THEN 1=1 ELSE 1=0 END AS x",
        "SELECT COALESCE(NULL,1=1,1=0) AS x",
        "SELECT IF(1,1 AND 1,1 AND 0) AS x",
        "SELECT IF(1,NOT 0,NOT 1) AS x",
        "SELECT IF(1,1 IS NOT NULL,1 IS NULL) AS x",
        "SELECT IF(1,1 IN (1),1 IN (2)) AS x",
        "SELECT IF(1,1 BETWEEN 0 AND 2,1 BETWEEN 2 AND 3) AS x",
        "SELECT IF(1,'a' LIKE 'a','a' LIKE 'b') AS x",
    ] {
        let result = sql(&mut session, query);
        assert_eq!(result.columns[0].kind, "boolean", "{query}");
        assert_eq!(result.rows, vec![vec![Cell::Int(1)]], "{query}");
    }
    sql(
        &mut session,
        "CREATE TABLE types(i INT, u INT UNSIGNED, b BOOL)",
    );
    for query in [
        "SELECT COALESCE(i,u) FROM types",
        "SELECT IF(1,i,u) FROM types",
        "SELECT CASE WHEN 1 THEN i ELSE u END FROM types",
        "SELECT COALESCE(u,0) FROM types",
        "SELECT IF(1,TRUE,'a')",
        "SELECT CASE TRUE WHEN 2 THEN 1 ELSE 0 END",
        "SELECT CASE 2 WHEN TRUE THEN 1 ELSE 0 END",
        "SELECT NULLIF(2,TRUE)",
        "SELECT NULLIF(TRUE,2)",
        "SELECT CASE b WHEN i THEN 1 ELSE 0 END FROM types",
        "SELECT CASE i WHEN b THEN 1 ELSE 0 END FROM types",
        "SELECT NULLIF(i,b) FROM types",
        "SELECT NULLIF(b,i) FROM types",
    ] {
        assert_eq!(
            session.execute(query, &[], false).unwrap_err().code,
            1235,
            "{query}"
        );
    }
}

#[test]
fn table_conditions_work_in_projection_filter_join_write_and_prepared() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE t(id INT PRIMARY KEY,i INT,s VARCHAR(10))",
    );
    // The binder must reject unsupported branches before reading the empty table.
    assert!(
        session
            .execute("SELECT IF(id=1,i,2.5) FROM t", &[], false)
            .is_err()
    );
    sql(
        &mut session,
        "INSERT INTO t VALUES(1,1,NULL),(2,2,'two'),(3,NULL,'three')",
    );
    let result = sql(
        &mut session,
        "SELECT id,CASE WHEN i=1 THEN 'one' ELSE s END AS x,COALESCE(i,0) AS n FROM t ORDER BY id",
    );
    assert_eq!(result.columns[1].kind, "varchar");
    assert_eq!(result.columns[2].kind, "int");
    assert_eq!(
        result.rows,
        vec![
            vec![Cell::Int(1), Cell::Text("one".into()), Cell::Int(1)],
            vec![Cell::Int(2), Cell::Text("two".into()), Cell::Int(2)],
            vec![Cell::Int(3), Cell::Text("three".into()), Cell::Int(0)],
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT a.id FROM t a JOIN t b ON a.id=b.id WHERE IFNULL(b.i,0)=0"
        )
        .rows,
        vec![vec![Cell::Int(3)]]
    );
    let query = "SELECT id FROM t WHERE IF(?,i,0)=1 ORDER BY id";
    assert_eq!(session.execute(query, &[], true).unwrap().parameters, 1);
    assert_eq!(
        session.execute(query, &[Cell::Int(1)], false).unwrap().rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        session.execute(query, &[Cell::Null], false).unwrap().rows,
        Vec::<Vec<Cell>>::new()
    );
    assert_eq!(
        sql(&mut session, "UPDATE t SET s='hit' WHERE COALESCE(i,0)=0").affected,
        1
    );
    assert_eq!(
        sql(
            &mut session,
            "DELETE FROM t WHERE CASE WHEN i=2 THEN 1 ELSE 0 END=1"
        )
        .affected,
        1
    );
    assert_eq!(
        sql(&mut session, "SELECT id FROM t ORDER BY id").rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(3)]]
    );
}

#[test]
fn conditional_views_are_not_persisted_for_old_readers() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE t(i INT)");
    sql(&mut session, "CREATE VIEW good AS SELECT i FROM t");
    for query in [
        "CREATE VIEW bad_case AS SELECT CASE WHEN i=1 THEN i ELSE 0 END AS x FROM t",
        "CREATE VIEW bad_nested AS SELECT i FROM t WHERE COALESCE(i,0)=1",
    ] {
        assert_eq!(
            session.execute(query, &[], false).unwrap_err().code,
            1235,
            "{query}"
        );
    }
    assert!(
        session
            .execute("SELECT COALESCE(i,0) FROM good", &[], false)
            .is_ok()
    );
}
