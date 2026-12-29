use crate::common::{Fixture, sql};
use mors_kernel::engine::Cell;
fn text(s: &str) -> Cell {
    Cell::Text(s.into())
}

#[test]
fn conv_parses_complete_strings_and_preserves_unsigned_boundaries() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    let r = sql(
        &mut s,
        "SELECT CONV('FF',16,10),CONV('18446744073709551615',10,16),CONV('-9223372036854775808',10,16),CONV('+9223372036854775808',10,16),CONV('-9223372036854775809',10,16),CONV('18446744073709551616',10,16),CONV('1_0',10,2),CONV('0xff',16,10),CONV('',10,2),CONV('  +10  ',10,16),CONV('1.5',10,2),CONV('你好',36,10),CONV(X'6666',16,10),CONV(X'ff',16,10)",
    );
    assert_eq!(
        r.rows,
        vec![vec![
            text("255"),
            text("ffffffffffffffff"),
            text("8000000000000000"),
            Cell::Null,
            Cell::Null,
            Cell::Null,
            Cell::Null,
            Cell::Null,
            Cell::Null,
            text("a"),
            Cell::Null,
            Cell::Null,
            text("255"),
            Cell::Null
        ]]
    );
    assert!(r.columns.iter().all(|c| c.kind == "varchar"));
    assert_eq!(sql(&mut s,"SELECT CONV('\u{0085}10\u{3000}',10,2),CONV('10\0',10,2),CONV('\u{001c}10',10,2),CONV('-0',10,2),CONV('Z',36,10)").rows,vec![vec![text("1010"),Cell::Null,Cell::Null,text("0"),text("35")]]);
}

#[test]
fn conv_numeric_sources_ignore_from_base_and_truncate_floats() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE conv_values(id INT,n BIGINT,u BIGINT UNSIGNED,f FLOAT,d DOUBLE)",
    );
    sql(
        &mut s,
        "INSERT INTO conv_values VALUES(1,-1,18446744073709551615,-1.9,1.9),(2,NULL,NULL,NULL,NULL)",
    );
    assert_eq!(sql(&mut s,"SELECT CONV(n,2,16),CONV(u,2,16),CONV(f,36,16),CONV(d,36,16) FROM conv_values ORDER BY id").rows,vec![vec![text("ffffffffffffffff"),text("ffffffffffffffff"),text("ffffffffffffffff"),text("1")],vec![Cell::Null;4]]);
    assert_eq!(sql(&mut s,"SELECT CONV(10,2,16),CONV('10',2,16),CONV(1.9e0,2,16),CONV(-1.9e0,2,16),CONV(NULL,10,2)").rows,vec![vec![text("a"),text("2"),text("1"),text("ffffffffffffffff"),Cell::Null]]);
}

#[test]
fn conv_bases_are_constant_int64_and_errors_precede_null_input() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    assert_eq!(
        sql(
            &mut s,
            "SELECT CONV('ff',(8+8),CAST('10' AS SIGNED)),CONV('ff',CAST(NULL AS SIGNED),10)"
        )
        .rows,
        vec![vec![text("255"), Cell::Null]]
    );
    let error = s.execute("SELECT CONV(NULL,1,10)", &[], false).unwrap_err();
    assert_eq!(error.code, 20301);
    assert_eq!(
        error.message,
        "invalid input: conv base must be between 2 and 36, got from_base=1, to_base=10"
    );
    sql(&mut s, "CREATE TABLE conv_empty(b BIGINT,n VARCHAR(10))");
    crate::common::check_view(&mut s, "CREATE VIEW conv_v AS SELECT CONV('10',10,2)");
    for q in [
        "SELECT CONV(n,b,10) FROM conv_empty",
        "SELECT CONV('1',10,NULL)",
        "SELECT CONV('1',10,'16')",
        "SELECT CONV('1',CAST(10 AS INT),16)",
        "SELECT CONV('1',10.0,16)",
        "SELECT CONV('1',ABS(10),16)",
        "SELECT CONV(TRUE,10,16)",
        "SELECT CONV(1.5,10,16)",
        "SELECT CONV(CAST(1.5 AS DECIMAL(4,1)),10,16)",
        "SELECT CONV(1e50,10,16)",
        "SELECT CONV('1',10,37)",
        "SELECT CONV('1',-10,16)",
        "SELECT CONV('1',10)",
    ] {
        assert!(s.execute(q, &[], false).is_err(), "{q}");
    }
    // Untyped base placeholders cannot satisfy the fixed INT64 matcher.
    assert!(s.execute("SELECT CONV('1',?,?)", &[], true).is_err());
}

#[test]
fn conv_composes_in_prepared_queries_and_atomic_writes() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    let q = "SELECT CONV(?,16,10) AS converted";
    assert_eq!(s.execute(q, &[], true).unwrap().parameters, 1);
    assert_eq!(
        s.execute(q, &[text("ff")], false).unwrap().rows,
        vec![vec![text("255")]]
    );
    sql(
        &mut s,
        "CREATE TABLE conv_dml(id INT PRIMARY KEY,n BIGINT,s VARCHAR(64))",
    );
    sql(&mut s, "INSERT INTO conv_dml VALUES(1,1,'10'),(2,2,'11')");
    sql(&mut s, "UPDATE conv_dml SET s=CONV(n,2,16)");
    assert_eq!(
        sql(
            &mut s,
            "SELECT GROUP_CONCAT(CONV(s,16,10)),SUM(CAST(CONV(n,2,10) AS SIGNED)) FROM conv_dml"
        )
        .rows,
        vec![vec![text("1,2"), Cell::Int(3)]]
    );
    assert!(
        s.execute("UPDATE conv_dml SET s=CONV(1e20*n,10,16)", &[], false)
            .is_err()
    );
    assert_eq!(
        sql(&mut s, "SELECT s FROM conv_dml ORDER BY id").rows,
        vec![vec![text("1")], vec![text("2")]]
    );
}

#[test]
fn conv_bounds_large_inputs_without_expanding_output() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    let mut value = "0".repeat(4 * 1024 * 1024);
    value.pop();
    value.push('1');
    assert_eq!(
        s.execute("SELECT CONV(?,10,2)", &[text(&value)], false)
            .unwrap()
            .rows,
        vec![vec![text("1")]]
    );
    value.push('0');
    assert!(
        s.execute("SELECT CONV(?,10,2)", &[text(&value)], false)
            .is_err()
    );
}
