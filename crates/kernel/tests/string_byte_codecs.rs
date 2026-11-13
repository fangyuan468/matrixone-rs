mod common;

use common::{Fixture, sql};
use mors_kernel::engine::Cell;

fn text(value: &str) -> Cell {
    Cell::Text(value.into())
}

#[test]
fn ascii_and_ord_preserve_byte_values_and_fixed_mo_little_endian_order() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    let result = sql(
        &mut s,
        "SELECT ASCII('你好'),ORD('你好'),ASCII('🙂'),ORD('🙂'),ASCII(X'ff'),ORD(X'e4b8'),ORD(X'61ff'),ASCII(''),ORD(''),ASCII(NULL),ORD(NULL)",
    );
    assert_eq!(
        result.rows,
        vec![vec![
            Cell::Int(228),
            Cell::Int(10534372),
            Cell::Int(240),
            Cell::Int(2191106032),
            Cell::Int(255),
            Cell::Int(228),
            Cell::Int(97),
            Cell::Int(0),
            Cell::Int(0),
            Cell::Null,
            Cell::Null
        ]]
    );
    assert_eq!(result.columns[0].kind, "uint8");
    assert_eq!(result.columns[1].kind, "int");
    assert_eq!(sql(&mut s, "SELECT ASCII(-9223372036854775808),ASCII(18446744073709551615),ASCII(-18446744073709551616),ASCII(18446744073709551616),ASCII(0.9),ASCII(-0.5),ASCII(4.940656458412465441765687928682213723651e-324),ASCII(CAST(1.20 AS DECIMAL(10,2))),ORD(12),ASCII(TRUE)").rows,
        vec![vec![Cell::Int(45),Cell::Int(49),Cell::Int(45),Cell::Int(49),Cell::Int(48),Cell::Int(45),Cell::Int(53),Cell::Int(49),Cell::Int(49),Cell::Int(49)]]);
}

#[test]
fn char_uses_fixed_mo_low_bytes_nulls_and_checked_noninteger_conversions() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    assert_eq!(sql(&mut s, "SELECT CHAR(228,184,173),CHAR(-1,256,511),CHAR(18446744073709551615),CHAR(9223372036854775808),CHAR(-9223372036854775808,9223372036854775807),CHAR(65.5,'67',CAST(68.2 AS DECIMAL(10,1))),CHAR(65,NULL),CHAR(NULL,65),HEX(CHAR(0)),CHAR(65,66,67)").rows,
        vec![vec![text("中"),Cell::Binary(vec![0,0,255]),text("\0"),text("\0"),Cell::Binary(vec![0,255]),text("BCD"),Cell::Null,Cell::Null,text("00"),text("ABC")]]);
    for query in [
        "SELECT CHAR()",
        "SELECT CHAR(TRUE)",
        "SELECT CHAR(1=1)",
        "SELECT CHAR(((1=1)))",
        "SELECT CHAR(NULL IS NULL)",
        "SELECT CHAR(DATE '2024-01-01')",
        "SELECT CHAR('bad')",
        "SELECT CHAR(NULL,'bad')",
        "SELECT CHAR('18446744073709551615')",
        "SELECT CHAR(1e50)",
        "SELECT CHAR(BINARY '65')",
    ] {
        assert!(s.execute(query, &[], false).is_err(), "{query}");
    }
}

#[test]
fn unhex_decodes_odd_digits_raw_bytes_and_invalid_input_to_null_with_blob_type() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    let result = sql(
        &mut s,
        "SELECT UNHEX('abc'),UNHEX('Ff00'),UNHEX(''),UNHEX(NULL),UNHEX('zz'),UNHEX(' 41'),UNHEX('0x41'),UNHEX('é'),UNHEX(41),HEX(UNHEX(18446744073709551615)),UNHEX(HEX(X'ff00')),ORD(UNHEX('e4bda0')),QUOTE(UNHEX('27')),HEX(CHAR(ASCII('A'),ASCII('B')))",
    );
    assert_eq!(
        result.rows,
        vec![vec![
            Cell::Binary(vec![10, 188]),
            Cell::Binary(vec![255, 0]),
            Cell::Binary(vec![]),
            Cell::Null,
            Cell::Null,
            Cell::Null,
            Cell::Null,
            Cell::Null,
            Cell::Binary(vec![65]),
            text("18446744073709551615"),
            Cell::Binary(vec![255, 0]),
            Cell::Int(10534372),
            text("''''"),
            text("4142")
        ]]
    );
    assert!(
        result.columns[..9]
            .iter()
            .all(|column| column.kind == "blob")
    );
    assert_eq!(
        s.execute(
            "SELECT UNHEX(?)",
            &[text(&"a".repeat(8 * 1024 * 1024 + 1))],
            false
        )
        .unwrap_err()
        .message,
        "UNHEX result exceeds 4 MiB"
    );
    assert!(s.execute("SELECT UNHEX()", &[], false).is_err());
    assert!(s.execute("SELECT ASCII('a','b')", &[], false).is_err());
    assert!(s.execute("SELECT ORD('a','b')", &[], false).is_err());
}

#[test]
fn byte_codecs_compose_in_dml_aggregates_and_prepared_queries_without_partial_writes() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE codecs(id INT PRIMARY KEY,s VARCHAR(20),b BLOB,n INT)",
    );
    sql(
        &mut s,
        "INSERT INTO codecs VALUES(1,CHAR(65,66),UNHEX('00ff'),65),(2,NULL,NULL,66)",
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT MAX(ASCII(s)),MAX(ORD(s)),HEX(MAX(b)) FROM codecs"
        )
        .rows,
        vec![vec![Cell::Int(65), Cell::Int(65), text("00FF")]]
    );
    let query = "SELECT ASCII(s),ORD(s),CHAR(n,?),HEX(UNHEX(?)) FROM codecs WHERE id=?";
    assert_eq!(s.execute(query, &[], true).unwrap().parameters, 3);
    assert_eq!(
        s.execute(query, &[Cell::Int(67), text("abc"), Cell::Int(1)], false)
            .unwrap()
            .rows,
        vec![vec![Cell::Int(65), Cell::Int(65), text("AC"), text("0ABC")]]
    );
    let before = sql(&mut s, "SELECT s,HEX(b) FROM codecs ORDER BY id").rows;
    assert!(
        s.execute(
            "UPDATE codecs SET s=CHAR(IF(id=1,'67','bad')),b=UNHEX('abcd')",
            &[],
            false
        )
        .is_err()
    );
    assert_eq!(
        sql(&mut s, "SELECT s,HEX(b) FROM codecs ORDER BY id").rows,
        before
    );
    sql(&mut s, "BEGIN");
    sql(&mut s, "UPDATE codecs SET s=CHAR(n),b=UNHEX('e4bda0')");
    sql(&mut s, "ROLLBACK");
    assert_eq!(
        sql(&mut s, "SELECT s,HEX(b) FROM codecs ORDER BY id").rows,
        before
    );
    for query in [
        "CREATE VIEW av AS SELECT ASCII(s) FROM codecs",
        "CREATE VIEW ov AS SELECT ORD(s) FROM codecs",
        "CREATE VIEW cv AS SELECT CHAR(n) FROM codecs",
        "CREATE VIEW uv AS SELECT UNHEX(s) FROM codecs",
    ] {
        assert!(s.execute(query, &[], false).is_err(), "{query}");
    }
}
