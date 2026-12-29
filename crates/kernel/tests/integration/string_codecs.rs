use crate::common::{Fixture, sql};
use mors_kernel::engine::Cell;

#[test]
fn base64_bytes_padding_invalid_input_and_metadata() {
    let f = Fixture::new();
    let mut s = f.session();
    let r = sql(
        &mut s,
        "SELECT TO_BASE64('blue'),FROM_BASE64('Ymx1ZQ=='),FROM_BASE64('Zh=='),FROM_BASE64('!'),TO_BASE64(NULL),FROM_BASE64('')",
    );
    assert_eq!(
        r.rows,
        vec![vec![
            Cell::Text("Ymx1ZQ==".into()),
            Cell::Binary(b"blue\0\0".to_vec()),
            Cell::Binary(b"f\0\0".to_vec()),
            Cell::Null,
            Cell::Null,
            Cell::Binary(vec![])
        ]]
    );
    assert_eq!(r.columns[0].kind, "text");
    assert_eq!(r.columns[1].kind, "blob");
    assert_eq!(
        sql(
            &mut s,
            "SELECT FROM_BASE64('YQ==\\r\\n'),FROM_BASE64('Y Q=='),TO_BASE64(-123)"
        )
        .rows,
        vec![vec![
            Cell::Binary(b"a\0\0".to_vec()),
            Cell::Null,
            Cell::Text("LTEyMw==".into())
        ]]
    );
}

#[test]
fn serial_typed_values_nulls_bytes_and_extract() {
    let f = Fixture::new();
    let mut s = f.session();
    assert_eq!(
        sql(
            &mut s,
            "SELECT HEX(SERIAL(1,'a')),HEX(SERIAL_FULL(NULL,'a')),SERIAL(NULL,1)"
        )
        .rows,
        vec![vec![
            Cell::Text("3B150146016100".into()),
            Cell::Text("0046016100".into()),
            Cell::Null
        ]]
    );
    let r = sql(
        &mut s,
        "SELECT SERIAL_EXTRACT(SERIAL(1,'a'),0 AS BIGINT),SERIAL_EXTRACT(SERIAL(1,'a'),1 AS VARCHAR(4)),SERIAL_EXTRACT(SERIAL_FULL(NULL,1),0 AS INT),HEX(SERIAL_EXTRACT(SERIAL(UNHEX('FF0001')),0 AS BLOB))",
    );
    assert_eq!(
        r.rows,
        vec![vec![
            Cell::Int(1),
            Cell::Text("a".into()),
            Cell::Null,
            Cell::Text("FF0001".into())
        ]]
    );
    assert_eq!(
        r.columns[0].name,
        "SERIAL_EXTRACT(SERIAL(1, a), 0 as bigint)"
    );
    for (q, message) in [
        (
            "SELECT SERIAL_EXTRACT(SERIAL(1),0 AS INT)",
            "provided type did not match the expected type",
        ),
        (
            "SELECT SERIAL_EXTRACT(SERIAL(1),1 AS BIGINT)",
            "index out of range",
        ),
        (
            "SELECT SERIAL_EXTRACT(SERIAL(1),-1 AS BIGINT)",
            "index out of range",
        ),
        (
            "SELECT SERIAL_EXTRACT(UNHEX('461261'),0 AS VARCHAR(5))",
            "malformed serial input",
        ),
    ] {
        let e = s.execute(q, &[], false).unwrap_err();
        assert_eq!(e.code, 20101);
        assert_eq!(e.message, format!("internal error: {message}"));
    }
}

#[test]
fn serial_numeric_widths_exact_decimal_and_vector_bytes() {
    let f = Fixture::new();
    let mut s = f.session();
    assert_eq!(sql(&mut s,"SELECT SERIAL_EXTRACT(SERIAL(CAST(-9223372036854775808 AS BIGINT)),0 AS BIGINT),SERIAL_EXTRACT(SERIAL(CAST(18446744073709551615 AS BIGINT UNSIGNED)),0 AS BIGINT UNSIGNED),SERIAL_EXTRACT(SERIAL(CAST(-12.34 AS DECIMAL(18,2))),0 AS DECIMAL(18,2)),SERIAL_EXTRACT(SERIAL(CAST(99999999999999999999.12 AS DECIMAL(38,2))),0 AS DECIMAL(38,2))").rows,
    vec![vec![Cell::Int(i64::MIN),Cell::UInt(u64::MAX),Cell::Decimal("-12.34".into()),Cell::Decimal("99999999999999999999.12".into())]]);
    assert_eq!(sql(&mut s,"SELECT SERIAL_EXTRACT(SERIAL(CAST('[1,2,3]' AS VECF32(3))),0 AS VECF32(3)),SERIAL_EXTRACT(SERIAL('adam'),0 AS VECF32(4))").rows,
        vec![vec![Cell::Vector(vec![1.,2.,3.]),Cell::Vector(vec![f32::from_le_bytes(*b"adam")])]]);
    assert!(
        s.execute(
            "SELECT SERIAL_EXTRACT(SERIAL('abc'),0 AS VECF32(3))",
            &[],
            false
        )
        .is_err()
    );
}

#[test]
fn serial_order_and_aggregate_derived_extract() {
    let f = Fixture::new();
    let mut s = f.session();
    sql(&mut s, "CREATE TABLE t(n INT, v VARCHAR(10))");
    sql(
        &mut s,
        "INSERT INTO t VALUES(-2,'z'),(1,'a'),(2,NULL),(3,'b')",
    );
    assert_eq!(sql(&mut s,"SELECT SERIAL_EXTRACT(MIN(SERIAL(n,v)),0 AS INT),SERIAL_EXTRACT(MAX(SERIAL(n,v)),0 AS INT),SERIAL_EXTRACT(MAX(SERIAL_FULL(n,v)),0 AS INT) FROM t").rows,
        vec![vec![Cell::Int(-2),Cell::Int(3),Cell::Int(3)]]);
    assert_eq!(
        sql(
            &mut s,
            "SELECT SERIAL_EXTRACT(x,0 AS INT) FROM (SELECT MIN(SERIAL_FULL(n,v)) AS x FROM t)"
        )
        .rows,
        vec![vec![Cell::Int(-2)]]
    );
}

#[test]
fn codecs_support_views_and_reject_unimplemented_types_and_public_internal_spelling() {
    let f = Fixture::new();
    let mut s = f.session();
    for ddl in [
        "CREATE VIEW v AS SELECT SERIAL(1)",
        "CREATE VIEW v AS SELECT TO_BASE64('a')",
    ] {
        crate::common::check_view(&mut s, ddl);
    }
    for q in [
        "SELECT SERIAL()",
        "SELECT FROM_BASE64()",
        "SELECT SERIAL(CAST('2026-01-01' AS DATE))",
        "SELECT SERIAL_EXTRACT(SERIAL(1),0,CAST(NULL AS BIGINT))",
        "SELECT SERIAL_EXTRACT(SERIAL(1),0 AS DECIMAL(65))",
    ] {
        assert!(s.execute(q, &[], false).is_err(), "{q}");
    }
}

#[test]
fn codecs_budget_failure_rolls_back_insert() {
    let f = Fixture::new();
    let mut s = f.session();
    sql(&mut s, "CREATE TABLE t(v TEXT)");
    assert_eq!(
        s.execute(
            "INSERT INTO t VALUES('kept'),(TO_BASE64(?))",
            &[Cell::Text("a".repeat(3145729))],
            false
        )
        .unwrap_err()
        .code,
        1037
    );
    assert!(sql(&mut s, "SELECT * FROM t").rows.is_empty());
    assert_eq!(
        s.execute(
            "SELECT SERIAL(?)",
            &[Cell::Text("a".repeat(4194304))],
            false
        )
        .unwrap_err()
        .code,
        1037
    );
}

#[test]
fn unaliased_single_derived_source_keeps_binding_and_prepare_guards() {
    let f = Fixture::new();
    let mut s = f.session();
    assert_eq!(
        sql(&mut s, "SELECT n FROM (SELECT 1 AS n)").rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(&mut s, "SELECT n FROM (SELECT n FROM (SELECT 2 AS n))").rows,
        vec![vec![Cell::Int(2)]]
    );
    assert!(
        s.execute("SELECT absent.n FROM (SELECT 1 AS n)", &[], false)
            .is_err()
    );
    assert!(
        s.execute("SELECT n FROM (SELECT 1 AS n,2 AS n)", &[], false)
            .is_err()
    );
    assert!(
        s.execute(
            "SELECT x.n FROM (SELECT 1 AS n) x JOIN (SELECT 2 AS n) y ON x.n=y.n",
            &[],
            false
        )
        .unwrap()
        .rows
        .is_empty()
    );
    let r = s
        .execute(
            "SELECT SERIAL_EXTRACT(SERIAL(?),0 AS BIGINT)",
            &[Cell::Int(4)],
            false,
        )
        .unwrap();
    assert_eq!(r.rows, vec![vec![Cell::Int(4)]]);
    let prepared = s
        .execute("SELECT SERIAL_EXTRACT(SERIAL(?),0 AS BIGINT)", &[], true)
        .unwrap();
    assert_eq!(prepared.parameters, 1);
}
#[test]
fn codecs_honor_session_cancellation() {
    use std::sync::atomic::Ordering;
    let f = Fixture::new();
    let mut s = f.session();
    s.cancel.store(true, Ordering::Relaxed);
    assert_eq!(
        s.execute("SELECT SERIAL(1)", &[], false).unwrap_err().code,
        1317
    );
    s.cancel.store(false, Ordering::Relaxed);
    assert_eq!(
        sql(&mut s, "SELECT TO_BASE64('abc')").rows,
        vec![vec![Cell::Text("YWJj".into())]]
    );
}
