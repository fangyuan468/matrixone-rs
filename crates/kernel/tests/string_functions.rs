mod common;

use common::{Fixture, sql};
use mors_kernel::engine::Cell;

#[test]
fn string_lengths_and_concatenation_work_in_scalar_grouped_and_write_paths() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    let result = sql(
        &mut session,
        "SELECT LENGTH('你好'), OCTET_LENGTH('é'), CHAR_LENGTH('你好'), LENGTHUTF8('é'), LENGTH(NULL), LENGTH(-12)",
    );
    assert_eq!(
        result.rows,
        vec![vec![
            Cell::Int(6),
            Cell::Int(2),
            Cell::UInt(2),
            Cell::UInt(1),
            Cell::Null,
            Cell::Int(3)
        ]]
    );
    assert_eq!(result.columns[0].kind, "int");
    assert_eq!(result.columns[2].kind, "uint64");
    assert_eq!(result.columns[0].name, "LENGTH(你好)");
    assert_eq!(result.columns[4].name, "LENGTH(null)");
    let mut nested = "'abc'".to_string();
    for _ in 0..20 {
        nested = format!("LENGTH({nested})");
    }
    assert_eq!(
        sql(&mut session, &format!("SELECT {nested}")).rows,
        vec![vec![Cell::Int(1)]]
    );
    for _ in 20..25 {
        nested = format!("LENGTH({nested})");
        if let Ok(reply) = session.execute(&format!("SELECT {nested}"), &[], false) {
            assert_eq!(reply.rows, vec![vec![Cell::Int(1)]]);
        }
    }
    for _ in 25..40 {
        nested = format!("LENGTH({nested})");
    }
    assert!(
        session
            .execute(&format!("SELECT {nested}"), &[], false)
            .is_err()
    );
    assert_eq!(
        sql(&mut session, "SELECT CONCAT('a',NULL), CONCAT_WS(':','',NULL,3), CONCAT_WS(',',NULL,NULL), CONCAT_WS(NULL,'a')").rows,
        vec![vec![Cell::Null, Cell::Text(":3".into()), Cell::Null, Cell::Null]]
    );
    assert_eq!(
        sql(&mut session, "SELECT LENGTH(CAST('2020-01-01' AS DATE))").rows,
        vec![vec![Cell::Int(10)]]
    );
    sql(
        &mut session,
        "CREATE TABLE t(id INT PRIMARY KEY, s VARCHAR(20))",
    );
    sql(
        &mut session,
        "INSERT INTO t VALUES(1,'你好'),(2,'é'),(3,NULL)",
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT CHAR_LENGTH(s),COUNT(*) FROM t GROUP BY CHAR_LENGTH(s) ORDER BY CHAR_LENGTH(s)"
        )
        .rows,
        vec![
            vec![Cell::Null, Cell::Int(1)],
            vec![Cell::UInt(1), Cell::Int(1)],
            vec![Cell::UInt(2), Cell::Int(1)]
        ]
    );
    sql(
        &mut session,
        "UPDATE t SET s=CONCAT(s,'!') WHERE LENGTH(s)>2",
    );
    assert_eq!(
        sql(&mut session, "SELECT s FROM t WHERE id=1").rows,
        vec![vec![Cell::Text("你好!".into())]]
    );
    let prepared = "SELECT LENGTH(?), CONCAT_WS('-', 'id', ?)";
    assert_eq!(session.execute(prepared, &[], true).unwrap().parameters, 2);
    assert_eq!(
        session
            .execute(prepared, &[Cell::Text("é".into()), Cell::Int(42)], false)
            .unwrap()
            .rows,
        vec![vec![Cell::Int(2), Cell::Text("id-42".into())]]
    );
}

#[test]
fn string_functions_bound_results_reject_unimplemented_conversions_and_persisted_views() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE t(id INT PRIMARY KEY, s VARCHAR(65535))",
    );
    let value = "x".repeat(62_000);
    sql(&mut session, &format!("INSERT INTO t VALUES(1,'{value}')"));
    let expression = vec!["s"; 70].join(",");
    let error = session
        .execute(&format!("SELECT CONCAT({expression}) FROM t"), &[], false)
        .unwrap_err();
    assert_eq!(error.code, 1037);
    for invalid in [
        "SELECT CONCAT('a')",
        "SELECT LENGTH(1.5)",
        "SELECT 1 LIMIT LENGTH()",
        "CREATE VIEW v1 AS SELECT LENGTH(s) AS n FROM t",
        "CREATE VIEW v2 AS SELECT id FROM t WHERE LENGTH(s)>0",
        "CREATE VIEW v3 AS SELECT id FROM t ORDER BY LENGTH(s)",
    ] {
        assert!(session.execute(invalid, &[], false).is_err(), "{invalid}");
    }
    sql(&mut session, "CREATE VIEW v AS SELECT id FROM t");
    assert_eq!(
        sql(&mut session, "SELECT * FROM v").rows,
        vec![vec![Cell::Int(1)]]
    );
}
