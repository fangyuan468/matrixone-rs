mod common;
use common::{Fixture, sql};
use mors_kernel::engine::Cell;

#[test]
fn oct_text_and_temporal_sources_follow_date_then_signed_integer_order() {
    let f = Fixture::new();
    let mut s = f.session();
    for (input, number) in [
        ("1", 1u64),
        ("-1", u64::MAX),
        (" 077 ", 77),
        ("20240101", 2024),
        ("2220919", 222),
        ("200-1-1", 200),
        ("2024-02-29 99:99:99", 2024),
        ("2024-12-31 23:59:59.9999999", 2025),
    ] {
        let r = s
            .execute("SELECT OCT(?)", &[Cell::Text(input.into())], false)
            .unwrap();
        assert_eq!(
            r.rows,
            vec![vec![Cell::Decimal(format!("{number:o}"))]],
            "{input}"
        );
        assert_eq!(r.columns[0].kind, "decimal");
        assert_eq!(r.columns[0].length, Some(38));
        assert_eq!(r.columns[0].scale, Some(0));
    }
    sql(
        &mut s,
        "CREATE TABLE dates(d DATE,dt DATETIME(6),ts TIMESTAMP(6))",
    );
    sql(&mut s, "SET time_zone='+08:00'");
    sql(
        &mut s,
        "INSERT INTO dates VALUES('2024-01-01','2024-01-01 00:00:00','2024-01-01 00:00:00'),(NULL,NULL,NULL)",
    );
    assert_eq!(
        sql(&mut s, "SELECT OCT(d),OCT(dt),OCT(ts) FROM dates").rows,
        vec![vec![Cell::Decimal("3750".into()); 3], vec![Cell::Null; 3]]
    );
    sql(&mut s, "SET time_zone='+00:00'");
    assert_eq!(
        sql(&mut s, "SELECT OCT(ts) FROM dates WHERE d IS NOT NULL").rows,
        vec![vec![Cell::Decimal("3747".into())]]
    );
}

#[test]
fn oct_float_diagnostics_and_bounded_text_preserve_atomic_writes() {
    let f = Fixture::new();
    let mut s = f.session();
    for input in ["", "abc", "你好", "1.5", "9223372036854775808"] {
        let e = s
            .execute("SELECT OCT(?)", &[Cell::Text(input.into())], false)
            .unwrap_err();
        assert_eq!(e.code, 20203);
        assert_eq!(
            e.message,
            format!("invalid argument function oct, bad value {input}")
        );
    }
    for input in [1e50, -1e50, -0.0] {
        let e = s
            .execute("SELECT OCT(?)", &[Cell::Float(input)], false)
            .unwrap_err();
        assert_eq!(e.code, 20101);
        assert_eq!(
            e.message,
            "internal error: the input value is out of integer range"
        );
    }
    for input in [f64::NAN, f64::INFINITY] {
        assert!(
            s.execute("SELECT OCT(?)", &[Cell::Float(input)], false)
                .is_err()
        );
    }
    sql(
        &mut s,
        "CREATE TABLE oct_values(id INT PRIMARY KEY,n DECIMAL(38,0))",
    );
    let e = s
        .execute(
            "INSERT INTO oct_values VALUES(1,OCT(?)),(2,OCT(?))",
            &[Cell::Text("12".into()), Cell::Text("abc".into())],
            false,
        )
        .unwrap_err();
    assert_eq!(e.code, 20203);
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM oct_values").rows,
        vec![vec![Cell::Int(0)]]
    );
    assert_eq!(
        s.execute("SELECT OCT(?)", &[Cell::Text("1".repeat(65))], false)
            .unwrap_err()
            .code,
        1037
    );
    for query in [
        "SELECT OCT(CAST('1' AS BINARY))",
        "SELECT OCT(CAST('[1]' AS JSON))",
        "SELECT OCT(CAST('12:00:00' AS TIME))",
        "CREATE VIEW bad_oct AS SELECT OCT('12')",
    ] {
        assert!(s.execute(query, &[], false).is_err(), "{query}");
    }
}

#[test]
fn unknown_tests_nullness_without_truth_conversion_and_propagates_errors() {
    let f = Fixture::new();
    let mut s = f.session();
    for input in [
        "NULL",
        "TRUE",
        "FALSE",
        "0",
        "1",
        "'abc'",
        "CAST('2024-01-01' AS DATE)",
    ] {
        let r = sql(
            &mut s,
            &format!("SELECT {input} IS UNKNOWN,{input} IS NOT UNKNOWN"),
        );
        let null = input == "NULL";
        assert_eq!(
            r.rows,
            vec![vec![
                Cell::Int(i64::from(null)),
                Cell::Int(i64::from(!null))
            ]]
        );
        assert!(r.columns.iter().all(|c| c.kind == "boolean"));
    }
    assert_eq!(
        sql(&mut s, "SELECT OCT(NULL) IS UNKNOWN").columns[0].name,
        "OCT(null) is unknown"
    );
    assert_eq!(
        sql(&mut s, "SELECT OCT(NULL) IS NOT UNKNOWN").columns[0].name,
        "OCT(null) is not unknown"
    );
    sql(
        &mut s,
        "CREATE TABLE nulls(id INT PRIMARY KEY,v VARCHAR(20))",
    );
    sql(&mut s, "INSERT INTO nulls VALUES(1,NULL),(2,''),(3,'abc')");
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM nulls WHERE v IS UNKNOWN").rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(&mut s, "SELECT MAX(v) IS UNKNOWN FROM nulls").rows,
        vec![vec![Cell::Int(0)]]
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT IF(v IS UNKNOWN,'missing','present') FROM nulls WHERE id=1"
        )
        .rows,
        vec![vec![Cell::Text("missing".into())]]
    );
    assert!(
        s.execute("SELECT OCT('abc') IS UNKNOWN", &[], false)
            .is_err()
    );
    assert!(
        s.execute("SELECT CAST('[1]' AS JSON) IS UNKNOWN", &[], false)
            .is_err()
    );
    let query = "SELECT ? IS UNKNOWN,? IS NOT UNKNOWN";
    assert_eq!(s.execute(query, &[], true).unwrap().parameters, 2);
    assert_eq!(
        s.execute(query, &[Cell::Null, Cell::Text("abc".into())], false)
            .unwrap()
            .rows,
        vec![vec![Cell::Int(1), Cell::Int(1)]]
    );
    assert_eq!(
        sql(&mut s, "UPDATE nulls SET v='filled' WHERE v IS UNKNOWN").affected,
        1
    );
    assert_eq!(
        sql(&mut s, "DELETE FROM nulls WHERE v IS NOT UNKNOWN").affected,
        3
    );
    assert!(
        s.execute(
            "CREATE VIEW bad_unknown AS SELECT v IS UNKNOWN FROM nulls",
            &[],
            false
        )
        .is_err()
    );
}
