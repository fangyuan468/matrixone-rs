mod common;

use common::{Fixture, sql};
use mors_kernel::engine::Cell;

fn text(s: &str) -> Cell {
    Cell::Text(s.into())
}

#[test]
fn encode_decode_matches_pinned_mo_ciphertexts_and_return_types() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    let r = sql(
        &mut s,
        "SELECT HEX(ENCODE('mytext','mykeystring')),HEX(ENCODE('MatrixOne数据库','数据库passwd12345667')),DECODE(X'562c778a6367','mykeystring'),ENCODE('',''),DECODE(X'','')",
    );
    assert_eq!(
        r.rows,
        vec![vec![
            text("562C778A6367"),
            text("34B8B67B8C4EDF31009142BC6346E3C32B0C"),
            text("mytext"),
            Cell::Binary(vec![]),
            text("")
        ]]
    );
    assert_eq!(r.columns[3].kind, "blob");
    assert_eq!(r.columns[4].kind, "varchar");
    assert_eq!(
        sql(
            &mut s,
            "SELECT HEX(ENCODE(X'00ffc0800d0a',X'00ff80')),HEX(DECODE(X'837de95b57b6',X'00ff80'))"
        )
        .rows,
        vec![vec![text("837DE95B57B6"), text("00FFC0800D0A")]]
    );
}

#[test]
fn encode_decode_preserves_typed_conversion_null_and_invalid_utf8() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    let r = sql(
        &mut s,
        "SELECT DECODE(ENCODE(TRUE,123),123),DECODE(ENCODE(18446744073709551615,'k'),'k'),DECODE(ENCODE(CAST(1.20 AS DECIMAL(10,2)),'k'),'k'),DECODE(ENCODE(DATE '2024-01-02','k'),'k'),ENCODE(NULL,'k'),ENCODE('x',NULL),DECODE(NULL,'k'),DECODE(X'00',NULL)",
    );
    assert_eq!(
        r.rows,
        vec![vec![
            text("1"),
            text("18446744073709551615"),
            text("1.20"),
            text("2024-01-02"),
            Cell::Null,
            Cell::Null,
            Cell::Null,
            Cell::Null
        ]]
    );
    let query = "SELECT DECODE(ENCODE(?,?),?)";
    assert_eq!(s.execute(query, &[], true).unwrap().parameters, 3);
    assert_eq!(
        s.execute(
            query,
            &[
                Cell::Binary(vec![0, 255, 192, 128, 13, 10]),
                Cell::Binary(vec![0, 255, 128]),
                Cell::Binary(vec![0, 255, 128])
            ],
            false
        )
        .unwrap()
        .rows,
        vec![vec![Cell::Binary(vec![0, 255, 192, 128, 13, 10])]]
    );
    for query in [
        "SELECT ENCODE('x')",
        "SELECT DECODE('x','k','extra')",
        "SELECT ENCODE(CAST('{}' AS JSON),'k')",
        "SELECT ENCODE('x',CAST('{}' AS JSON))",
        "SELECT DECODE(CAST('{}' AS JSON),'k')",
    ] {
        assert!(s.execute(query, &[], false).is_err(), "{query}");
    }
}

#[test]
fn encode_decode_composes_in_dml_filters_and_transactions() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE TABLE codec(id INT,b BLOB,s VARCHAR(5))");
    sql(
        &mut s,
        "INSERT INTO codec VALUES(1,ENCODE('Hello','k'),'old'),(2,ENCODE('World','k'),'old'),(3,NULL,NULL)",
    );
    assert_eq!(
        sql(&mut s, "SELECT id FROM codec WHERE DECODE(b,'k')='Hello'").rows,
        vec![vec![Cell::Int(1)]]
    );
    let before = sql(&mut s, "SELECT s FROM codec ORDER BY id").rows;
    assert!(
        s.execute(
            "UPDATE codec SET s=CONCAT(DECODE(b,'k'),IF(id=1,'','x'))",
            &[],
            false
        )
        .is_err()
    );
    assert_eq!(sql(&mut s, "SELECT s FROM codec ORDER BY id").rows, before);
    sql(&mut s, "BEGIN");
    sql(&mut s, "UPDATE codec SET s=DECODE(b,'k')");
    assert_eq!(
        sql(&mut s, "SELECT s FROM codec ORDER BY id").rows,
        vec![vec![text("Hello")], vec![text("World")], vec![Cell::Null]]
    );
    sql(&mut s, "ROLLBACK");
    assert_eq!(sql(&mut s, "SELECT s FROM codec ORDER BY id").rows, before);
    for query in [
        "CREATE VIEW encoded_view AS SELECT ENCODE(s,'k') FROM codec",
        "CREATE VIEW decoded_view AS SELECT DECODE(b,'k') FROM codec",
    ] {
        assert!(s.execute(query, &[], false).is_err());
    }
}

#[test]
fn encode_decode_bounds_both_input_and_key() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    let limit = 4 * 1024 * 1024;
    for (data, key, digest) in [
        (vec![0; limit], vec![1], "b5cfa9d6c8febd618f91ac2843d50a1c"),
        (vec![0], vec![1; limit], "93b885adfe0da089cdf634904fd59f71"),
    ] {
        let r = s
            .execute(
                "SELECT LENGTH(ENCODE(?,?))",
                &[Cell::Binary(data.clone()), Cell::Binary(key.clone())],
                false,
            )
            .unwrap();
        assert_eq!(r.rows, vec![vec![Cell::Int(data.len() as i64)]]);
        let r = s
            .execute(
                "SELECT MD5(DECODE(ENCODE(?,?),?))",
                &[
                    Cell::Binary(data.clone()),
                    Cell::Binary(key.clone()),
                    Cell::Binary(key),
                ],
                false,
            )
            .unwrap();
        assert_eq!(r.rows, vec![vec![text(digest)]]);
    }
    for name in ["ENCODE", "DECODE"] {
        for args in [
            [Cell::Binary(vec![0; limit + 1]), text("k")],
            [text("x"), Cell::Binary(vec![0; limit + 1])],
        ] {
            assert_eq!(
                s.execute(&format!("SELECT {name}(?,?)"), &args, false)
                    .unwrap_err()
                    .message,
                "ENCODE/DECODE input or key exceeds 4 MiB"
            );
        }
    }
}
