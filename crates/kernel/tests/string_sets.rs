mod common;

use common::{Fixture, sql};
use mors_kernel::engine::Cell;

fn text(s: &str) -> Cell {
    Cell::Text(s.into())
}

#[test]
fn invalid_int32_cast_uses_parser_locations_without_rejecting_identifiers() {
    let f = Fixture::new();
    let mut s = f.session();
    for (query, column, near) in [
        (
            "SELECT MAKE_SET(CAST(5 AS INT32), 'a', 'b', 'c') AS make_set_int32;",
            31,
            " INT32), 'a', 'b', 'c') AS make_set_int32;",
        ),
        ("SELECT CAST(5 AS INT32)", 22, " INT32)"),
        ("SELECT CAST(5 AS `INT32`)", 24, " `INT32`)"),
        ("SELECT CAST(CAST(1 AS INT) AS INT32)", 35, " INT32)"),
    ] {
        let error = s.execute(query, &[], false).unwrap_err();
        assert_eq!(error.code, 1064, "{query}");
        assert_eq!(
            error.message,
            format!(
                "SQL parser error: You have an error in your SQL syntax; check the manual that corresponds to your MatrixOne server version for the right syntax to use. syntax error at line 1 column {column} near \"{near}\";"
            ),
            "{query}"
        );
    }
    let r = sql(
        &mut s,
        "SELECT 1 AS INT32,'INT32',CAST(5 AS SIGNED INTEGER),CAST(5 AS UNSIGNED INT)",
    );
    assert_eq!(r.columns[0].name, "INT32");
    assert_eq!(
        r.rows,
        vec![vec![
            Cell::Int(1),
            text("INT32"),
            Cell::Int(5),
            Cell::UInt(5)
        ]]
    );
}

#[test]
fn elt_checks_typed_indexes_and_preserves_selected_nulls_and_binary_result_type() {
    let f = Fixture::new();
    let mut s = f.session();
    let r = sql(
        &mut s,
        "SELECT ELT(1.9,'a','b','c'),ELT(2.9,'a','b','c'),ELT(TRUE,'a','b'),ELT(FALSE,'a'),ELT(NULL,'a'),ELT(0,'a'),ELT(-1,'a'),ELT(18446744073709551615,'a'),ELT(b'10','a','b'),ELT(1,NULL,'a'),ELT(2,NULL,'a'),ELT('2',NULL,42),ELT(1,UNHEX('ff'),'a'),ELT(1,'a',UNHEX('ff'))",
    );
    assert_eq!(
        r.rows,
        vec![vec![
            text("b"),
            text("c"),
            text("a"),
            Cell::Null,
            Cell::Null,
            Cell::Null,
            Cell::Null,
            Cell::Null,
            text("b"),
            Cell::Null,
            text("a"),
            text("42"),
            Cell::Binary(vec![255]),
            Cell::Binary(vec![97])
        ]]
    );
    assert_eq!(r.columns[12].kind, "blob");
    assert_eq!(r.columns[13].kind, "blob");
    for query in [
        "SELECT ELT(1)",
        "SELECT ELT('bad','a')",
        "SELECT ELT(DATE '2024-01-01','a')",
        "SELECT ELT(0,CAST('bad' AS INT))",
    ] {
        assert!(s.execute(query, &[], false).is_err(), "{query}");
    }
}

#[test]
fn field_uses_unicode_simple_folding_exact_homogeneous_integers_and_double_fallback() {
    let f = Fixture::new();
    let mut s = f.session();
    let r = sql(
        &mut s,
        "SELECT FIELD('Bb','a','bB','BB'),FIELD('Σ','ς'),FIELD('K','K'),FIELD('S','ſ'),FIELD('I','ı'),FIELD('İ','i'),FIELD('ẞ','ß'),FIELD('ß','ss'),FIELD(CHAR(255),CHAR(254)),FIELD(NULL,'a',NULL),FIELD('a',NULL,'A'),FIELD(18446744073709551615,18446744073709551614,18446744073709551615),FIELD(CAST(9007199254740993 AS UNSIGNED),CAST(9007199254740992 AS SIGNED)),FIELD(1,'1',1),FIELD(1,'bad',2),FIELD(1.5,CAST(1.5 AS DECIMAL(10,1)))",
    );
    assert_eq!(
        r.rows,
        vec![vec![
            Cell::UInt(2),
            Cell::UInt(1),
            Cell::UInt(1),
            Cell::UInt(1),
            Cell::UInt(0),
            Cell::UInt(0),
            Cell::UInt(1),
            Cell::UInt(0),
            Cell::UInt(1),
            Cell::UInt(0),
            Cell::UInt(2),
            Cell::UInt(2),
            Cell::UInt(1),
            Cell::UInt(1),
            Cell::UInt(0),
            Cell::UInt(1)
        ]]
    );
    assert!(r.columns.iter().all(|c| c.kind == "uint64"));
    for query in [
        "SELECT FIELD(1)",
        "SELECT FIELD(TRUE,FALSE)",
        "SELECT FIELD(1=1,1)",
        "SELECT FIELD(DATE '2024-01-01',1)",
        "SELECT FIELD(UNHEX('ff'),UNHEX('ff'))",
    ] {
        assert!(s.execute(query, &[], false).is_err(), "{query}");
    }
}

#[test]
fn set_functions_preserve_bit_order_null_defaults_empty_items_and_byte_types() {
    let f = Fixture::new();
    let mut s = f.session();
    let r = sql(
        &mut s,
        "SELECT MAKE_SET(7,'',NULL,'x'),MAKE_SET(NULL,'a'),MAKE_SET(0,'a'),MAKE_SET(-1,'a','b'),MAKE_SET(CAST(1.9 AS DOUBLE),'a','b'),MAKE_SET(3,UNHEX('ff'),'a'),EXPORT_SET(5,'Y','N','|',4),EXPORT_SET(0,'Y','N',',',0),EXPORT_SET(-1,'Y','N','',3),EXPORT_SET(5,NULL,'N',',',4),EXPORT_SET(5,'Y','N',NULL,4),EXPORT_SET(5,'Y','N',',',18446744073709551615),EXPORT_SET(CAST(1.9 AS DOUBLE),'Y','N','',2)",
    );
    assert_eq!(
        r.rows,
        vec![vec![
            text(",x"),
            Cell::Null,
            text(""),
            text("a,b"),
            text("a"),
            Cell::Binary(vec![255, 44, 97]),
            text("Y|N|Y|N"),
            text("N"),
            text("YYY"),
            Cell::Null,
            text("Y,N,Y,N"),
            text("Y"),
            text("YN")
        ]]
    );
    assert_eq!(r.columns[5].kind, "blob");
    let default = ["Y", "N", "Y"]
        .into_iter()
        .chain(std::iter::repeat_n("N", 61))
        .collect::<Vec<_>>()
        .join(",");
    assert_eq!(
        sql(
            &mut s,
            "SELECT EXPORT_SET(5,'Y','N'),EXPORT_SET(5,'Y','N',NULL,NULL)"
        )
        .rows,
        vec![vec![text(&default), text(&default)]]
    );
    let args = std::iter::repeat_n("'x'", 66).collect::<Vec<_>>().join(",");
    let expected = std::iter::repeat_n("x", 64).collect::<Vec<_>>().join(",");
    assert_eq!(
        sql(
            &mut s,
            &format!("SELECT MAKE_SET(18446744073709551615,{args})")
        )
        .rows,
        vec![vec![text(&expected)]]
    );
    for query in [
        "SELECT MAKE_SET(1)",
        "SELECT MAKE_SET(TRUE,'a')",
        "SELECT MAKE_SET(1=1,'a')",
        "SELECT MAKE_SET(1.9,'a')",
        "SELECT MAKE_SET(CAST(1 AS DECIMAL(10,0)),'a')",
        "SELECT EXPORT_SET(1,'a')",
        "SELECT EXPORT_SET(1,'a','b',',',1,2)",
        "SELECT EXPORT_SET(1e50,'a','b')",
    ] {
        assert!(s.execute(query, &[], false).is_err(), "{query}");
    }
}

#[test]
fn selections_compose_in_prepared_aggregate_dml_and_fail_without_partial_writes() {
    let f = Fixture::new();
    let mut s = f.session();
    sql(&mut s, "CREATE TABLE selection(id INT,s VARCHAR(10),n INT)");
    sql(&mut s, "INSERT INTO selection VALUES(1,'a',1),(2,'b',2)");
    let q = "SELECT ELT(n,s,?),MAKE_SET(n,s,?),EXPORT_SET(n,'Y','N','',2),FIELD(s,?,?) FROM selection ORDER BY id";
    assert_eq!(s.execute(q, &[], true).unwrap().parameters, 4);
    assert_eq!(
        s.execute(q, &[text("x"), text("z"), text("A"), text("B")], false)
            .unwrap()
            .rows,
        vec![
            vec![text("a"), text("a"), text("YN"), Cell::UInt(1)],
            vec![text("x"), text("z"), text("NY"), Cell::UInt(2)]
        ]
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT MAX(FIELD(s,'a','b')),MAX(ELT(n,'a','b')) FROM selection"
        )
        .rows,
        vec![vec![Cell::UInt(2), text("b")]]
    );
    let before = sql(&mut s, "SELECT * FROM selection ORDER BY id").rows;
    assert!(
        s.execute(
            "UPDATE selection SET s=ELT(n,'ok',REPEAT('x',11))",
            &[],
            false
        )
        .is_err()
    );
    assert_eq!(
        sql(&mut s, "SELECT * FROM selection ORDER BY id").rows,
        before
    );
    sql(&mut s, "BEGIN");
    sql(&mut s, "UPDATE selection SET s=MAKE_SET(n,'x','y')");
    sql(&mut s, "ROLLBACK");
    assert_eq!(
        sql(&mut s, "SELECT * FROM selection ORDER BY id").rows,
        before
    );
    assert!(
        s.execute(
            "SELECT EXPORT_SET(0,? ,?, '',64)",
            &[text("Y"), text(&"x".repeat(65537))],
            false
        )
        .is_err()
    );
    for q in [
        "CREATE VIEW ev AS SELECT ELT(n,s,s) FROM selection",
        "CREATE VIEW fv AS SELECT FIELD(s,s) FROM selection",
        "CREATE VIEW mv AS SELECT MAKE_SET(n,s) FROM selection",
        "CREATE VIEW xv AS SELECT EXPORT_SET(n,s,s) FROM selection",
    ] {
        assert!(s.execute(q, &[], false).is_err(), "{q}");
    }
}
