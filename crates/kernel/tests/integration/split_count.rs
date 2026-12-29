use crate::common::{Fixture, sql};
use mors_kernel::engine::Cell;

#[test]
fn direct_split_count_columns_cast_before_the_split_operation() {
    let f = Fixture::new();
    let mut s = f.session();
    for (kind, target) in [
        ("TINYINT", "uint"),
        ("SMALLINT", "uint"),
        ("MEDIUMINT", "uint"),
        ("INT", "uint"),
        ("BIGINT", "uint32"),
    ] {
        sql(
            &mut s,
            &format!("CREATE TABLE counts(v VARCHAR(10),n {kind})"),
        );
        sql(&mut s, "INSERT INTO counts VALUES('a::b',0),('a::b',-1)");
        for query in [
            "SELECT SPLIT_PART(v,'::',n) FROM counts",
            "SELECT DISTINCT (SPLIT_PART(v,'::',n)) AS part FROM counts ORDER BY part",
            "SELECT SPLIT_PART(NULL,'::',n) FROM counts",
        ] {
            let error = s.execute(query, &[], false).unwrap_err();
            assert_eq!(error.code, 1690);
            assert_eq!(
                error.message,
                format!("data out of range: data type {target}, value '-1'")
            );
        }
        sql(&mut s, "DELETE FROM counts WHERE n<0");
        let error = s
            .execute("SELECT SPLIT_PART(v,'::',n) FROM counts", &[], false)
            .unwrap_err();
        assert_eq!(error.code, 20301);
        assert!(error.message.contains("non-positive integer"));
        sql(&mut s, "DROP TABLE counts");
    }
    sql(
        &mut s,
        "CREATE TABLE counts(v VARCHAR(10),n BIGINT UNSIGNED)",
    );
    sql(
        &mut s,
        "INSERT INTO counts VALUES('a::b',0),('a::b',4294967296)",
    );
    let error = s
        .execute("SELECT SPLIT_PART(v,'::',n) FROM counts", &[], false)
        .unwrap_err();
    assert_eq!(
        error.message,
        "data out of range: data type uint32, value '4294967296'"
    );
}

#[test]
fn split_column_checks_do_not_evaluate_skipped_rows_or_branches() {
    let f = Fixture::new();
    let mut s = f.session();
    sql(
        &mut s,
        "CREATE TABLE counts(id INT PRIMARY KEY,v VARCHAR(10),n INT)",
    );
    sql(
        &mut s,
        "INSERT INTO counts VALUES(1,'a::b',2),(2,'a::b',0),(3,'a::b',-1)",
    );
    assert_eq!(
        sql(&mut s, "SELECT SPLIT_PART(v,'::',n) FROM counts WHERE id=1").rows,
        vec![vec![Cell::Text("b".into())]]
    );
    assert_eq!(
        sql(&mut s, "SELECT SPLIT_PART(v,'::',n) FROM counts LIMIT 1").rows,
        vec![vec![Cell::Text("b".into())]]
    );
    assert!(
        sql(&mut s, "SELECT SPLIT_PART(v,'::',n) FROM counts WHERE 1=0")
            .rows
            .is_empty()
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT IF(FALSE,SPLIT_PART(v,'::',n),'kept') FROM counts"
        )
        .rows,
        vec![vec![Cell::Text("kept".into())]; 3]
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT EXISTS(SELECT SPLIT_PART(v,'::',n) FROM counts)"
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
    // A separate function may fail before the count-column cast. Do not move
    // that cast ahead of other projection expressions.
    assert_eq!(
        s.execute(
            "SELECT SPLIT_PART(v,'::',0),SPLIT_PART(v,'::',n) FROM counts",
            &[],
            false,
        )
        .unwrap_err()
        .code,
        20301
    );
    sql(&mut s, "DELETE FROM counts WHERE id>1");
    sql(
        &mut s,
        "INSERT INTO counts VALUES(2,NULL,0),(3,'a::b',NULL)",
    );
    let query = "SELECT (SPLIT_PART(v,'::',n)) AS part FROM counts";
    let prepared = s.execute(query, &[], true).unwrap();
    assert_eq!(prepared.columns[0].name, "part");
    assert_eq!(prepared.columns[0].kind, "varchar");
    assert_eq!(
        sql(&mut s, query).rows,
        vec![
            vec![Cell::Text("b".into())],
            vec![Cell::Null],
            vec![Cell::Null]
        ]
    );
}

#[test]
fn split_count_column_validation_spans_input_batches() {
    let f = Fixture::new();
    let mut s = f.session();
    sql(&mut s, "CREATE TABLE counts(id INT PRIMARY KEY,n INT)");
    sql(
        &mut s,
        "INSERT INTO counts SELECT result, 0 FROM generate_series(1,2048) g",
    );
    sql(&mut s, "INSERT INTO counts VALUES(2049,-1)");
    let query = "SELECT SPLIT_PART('a::b','::',n) FROM counts";
    assert_eq!(s.execute(query, &[], false).unwrap_err().code, 1690);
}

#[test]
fn split_count_insert_select_keeps_failed_batches_atomic() {
    let f = Fixture::new();
    let mut s = f.session();
    sql(
        &mut s,
        "CREATE TABLE counts(id INT PRIMARY KEY,v VARCHAR(10),n INT)",
    );
    sql(
        &mut s,
        "CREATE TABLE output(id INT PRIMARY KEY,v VARCHAR(10))",
    );
    sql(
        &mut s,
        "INSERT INTO counts VALUES(1,'a::b',1),(2,'a::b',0),(3,'a::b',-1)",
    );
    let error = s
        .execute(
            "INSERT INTO output SELECT id,SPLIT_PART(v,'::',n) FROM counts",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!(error.code, 1690);
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM output").rows,
        vec![vec![Cell::Int(0)]]
    );
    for query in [
        "SELECT SPLIT_PART('a::b','::',-1)",
        "SELECT SPLIT_PART(v,'::',?) FROM counts",
    ] {
        let params = if query.contains('?') {
            vec![Cell::Int(-1)]
        } else {
            vec![]
        };
        assert_eq!(
            s.execute(query, &params, false).unwrap_err().message,
            "data out of range: data type uint32, value '-1'"
        );
    }
    crate::common::check_view_row_error(
        &mut s,
        "CREATE VIEW split_view AS SELECT SPLIT_PART(v,'::',n) FROM counts",
        1690,
        "22001",
        "data out of range: data type uint, value '-1'",
    );
}
