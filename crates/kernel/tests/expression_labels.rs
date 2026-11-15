mod common;

use common::{Fixture, sql};
use mors_kernel::engine::Cell;

#[test]
fn scalar_headings_follow_mo_format_for_execute_and_prepare() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for (query, heading) in [
        ("SELECT 'YES' = 'YES'", "YES = YES"),
        ("SELECT 'a' <> 'b'", "a != b"),
        ("SELECT 1+2*3", "1 + 2 * 3"),
        ("SELECT (1+2)*3", "(1 + 2) * 3"),
        ("SELECT NOT 0", "not 0"),
        ("SELECT NULL IS NULL", "null is null"),
        ("SELECT NULL IS NOT FALSE", "null is not false"),
        ("SELECT 'a' LIKE 'a'", "a like a"),
        ("SELECT 2 BETWEEN 1 AND 3", "2 between 1 and 3"),
        ("SELECT 2 IN (1,2)", "2 in (1, 2)"),
        ("SELECT HEX(X'ff')", "HEX(0xff)"),
        ("SELECT HEX(b'10')", "HEX(0b10)"),
        (
            "SELECT CAST('10 ' AS SIGNED INTEGER)",
            "cast(10  as integer)",
        ),
        (
            "SELECT CAST('2001-01-01' AS DATE)",
            "cast(2001-01-01 as date)",
        ),
        (
            "SELECT CASE WHEN 1=1 THEN 'x' ELSE 'y' END",
            "case when 1 = 1 then x else y end",
        ),
        ("SELECT CONCAT('a','b')", "CONCAT(a, b)"),
        ("SELECT CEIL('1.2')", "CEIL(1.2)"),
        ("SELECT 'x' COLLATE utf8mb4_bin", "x collate utf8mb4_bin"),
        ("SELECT ((1))", "1"),
        ("SELECT 'It''s'", "It's"),
        (r"SELECT 'a\n'", r"a\n"),
        (r"SELECT 'a\_%' LIKE 'a\_%'", r"a\_% like a\_%"),
    ] {
        let executed = sql(&mut session, query);
        assert_eq!(executed.columns[0].name, heading, "execute: {query}");
        let prepared = session.execute(query, &[], true).unwrap();
        assert_eq!(prepared.columns[0].name, heading, "prepare: {query}");
    }

    let prepared = session
        .execute("SELECT CONCAT(?,'x'), ? = 'YES'", &[], true)
        .unwrap();
    assert_eq!(prepared.parameters, 2);
    assert_eq!(
        prepared
            .columns
            .iter()
            .map(|column| column.name.as_str())
            .collect::<Vec<_>>(),
        ["CONCAT(?, x)", "? = YES"]
    );
}

#[test]
fn aggregate_derived_and_join_headings_share_the_same_format() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE t(g INT PRIMARY KEY,s VARCHAR(8))",
    );
    sql(&mut session, "INSERT INTO t VALUES(1,'a'),(2,'b')");

    let grouped = sql(
        &mut session,
        "SELECT g,CONCAT(s,'!'),SUM(DISTINCT g),MIN(CASE WHEN g=1 THEN 'a' ELSE 'b' END) FROM t GROUP BY g,s ORDER BY g",
    );
    assert_eq!(
        grouped
            .columns
            .iter()
            .map(|column| column.name.as_str())
            .collect::<Vec<_>>(),
        [
            "g",
            "CONCAT(s, !)",
            "SUM(distinct g)",
            "MIN(case when g = 1 then a else b end)",
        ]
    );
    assert_eq!(grouped.rows.len(), 2);

    let derived_query = "SELECT * FROM (SELECT 'YES' = 'YES' FROM t) d";
    for prepare in [false, true] {
        let derived = session.execute(derived_query, &[], prepare).unwrap();
        assert_eq!(derived.columns[0].name, "YES = YES");
        if !prepare {
            assert_eq!(derived.rows, vec![vec![Cell::Int(1)]; 2]);
        }
    }
    let prepared_derived = session
        .execute("SELECT * FROM (SELECT CONCAT(?,'x') FROM t) d", &[], true)
        .unwrap();
    assert_eq!(prepared_derived.columns[0].name, "CONCAT(?, x)");

    let joined = sql(
        &mut session,
        "SELECT 'YES' = 'YES',CONCAT(l.s,'!') FROM t l JOIN t r ON l.g=r.g",
    );
    assert_eq!(
        joined
            .columns
            .iter()
            .map(|column| column.name.as_str())
            .collect::<Vec<_>>(),
        ["YES = YES", "CONCAT(l.s, !)"]
    );
    assert_eq!(joined.rows.len(), 2);

    assert_eq!(
        sql(&mut session, "SELECT 'YES' = 'YES' AS chosen").columns[0].name,
        "chosen"
    );
    assert_eq!(
        sql(&mut session, "SELECT ((s)) FROM t ORDER BY g").columns[0].name,
        "s"
    );
}
