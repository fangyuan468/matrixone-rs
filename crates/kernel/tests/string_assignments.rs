mod common;
use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};

fn text(value: &str) -> Cell {
    Cell::Text(value.into())
}

#[test]
fn char_assignments_reject_overlong_spaces_without_partial_writes() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE TABLE t(id INT PRIMARY KEY,s CHAR(3))");
    sql(&mut s, "INSERT INTO t VALUES(1,'a  '),(2,'中文 ')");
    let before = sql(&mut s, "SELECT * FROM t ORDER BY id").rows;
    sql(&mut s, "BEGIN");
    for query in [
        "INSERT INTO t VALUES(3,'ok'),(4,'    ')",
        "INSERT INTO t VALUES(3,SPACE(4))",
        "INSERT INTO t SELECT 3,CONCAT('a','   ')",
        "UPDATE t SET s=CONCAT(s,' ')",
        "ALTER TABLE t ADD COLUMN bad CHAR(3) DEFAULT '    '",
    ] {
        assert!(s.execute(query, &[], false).is_err(), "{query}");
        assert_eq!(sql(&mut s, "SELECT * FROM t ORDER BY id").rows, before);
    }
    let query = "UPDATE t SET s=? WHERE id=1";
    s.execute(query, &[], true).unwrap();
    assert!(s.execute(query, &[text("a   ")], false).is_err());
    assert_eq!(sql(&mut s, "SELECT * FROM t ORDER BY id").rows, before);
    sql(&mut s, "ROLLBACK");
    assert_eq!(sql(&mut s, "SELECT * FROM t ORDER BY id").rows, before);
    assert_eq!(
        sql(&mut s, "SELECT CAST('a  ' AS CHAR(3))").rows,
        vec![vec![text("a  ")]]
    );
    assert!(
        s.execute("SELECT CAST('a   ' AS CHAR(3))", &[], false)
            .is_err()
    );
    // strToStr only checks positive widths; CHAR(0) preserves the bytes.
    assert_eq!(
        sql(&mut s, "SELECT CAST('a   ' AS CHAR(0))").rows,
        vec![vec![text("a   ")]]
    );
}

#[test]
fn oct_null_binds_through_string_writes_and_parameters() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    let result = sql(
        &mut s,
        "SELECT OCT(NULL),OCT((NULL)),CONCAT_WS(',',OCT(NULL),OCT(8))",
    );
    assert_eq!(result.rows, vec![vec![Cell::Null, Cell::Null, text("10")]]);
    assert_eq!(
        (
            result.columns[0].kind.as_str(),
            result.columns[0].length,
            result.columns[0].scale
        ),
        ("decimal", Some(38), Some(0))
    );
    sql(&mut s, "CREATE TABLE t(id INT PRIMARY KEY,s VARCHAR(30))");
    let query = "INSERT INTO t VALUES(?,OCT(?))";
    assert_eq!(s.execute(query, &[], true).unwrap().parameters, 2);
    s.execute(query, &[Cell::Int(1), Cell::Null], false)
        .unwrap();
    s.execute(query, &[Cell::Int(2), Cell::Int(8)], false)
        .unwrap();
    assert_eq!(
        sql(&mut s, "SELECT s FROM t ORDER BY id").rows,
        vec![vec![Cell::Null], vec![text("10")]]
    );
    assert!(s.execute("SELECT OCT('invalid')", &[], false).is_err());
}

#[test]
fn typed_string_writes_share_precision_timezone_and_insert_select() {
    let mut fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "SET time_zone='+08:00'");
    sql(
        &mut s,
        "CREATE TABLE typed_source(f FLOAT,d DOUBLE,n DECIMAL(20,6),b BOOL,day DATE,dt DATETIME(3),tm TIME(2),ts TIMESTAMP(3),sf TEXT,sn VARCHAR(40),sb CHAR(5))",
    );
    sql(
        &mut s,
        "INSERT INTO typed_source(f,d,n,b,day,dt,tm,ts) VALUES(0.1,1.25,12345678901234.123456,TRUE,'2024-02-29','2024-02-29 01:02:03.123','-12:34:56.78','2024-02-29 01:02:03.123')",
    );
    sql(&mut s, "SET time_zone='+00:00'");
    sql(&mut s, "UPDATE typed_source SET sf=f,sn=n,sb=b");
    assert_eq!(
        sql(&mut s, "SELECT sf,sn,sb FROM typed_source").rows,
        vec![vec![text("0.1"), text("12345678901234.123456"), text("1")]]
    );
    sql(
        &mut s,
        "CREATE TABLE text_target(a TEXT,b VARCHAR(40),c CHAR(40),d VARCHAR(40),e TEXT,f TEXT,g TEXT,h TEXT)",
    );
    sql(
        &mut s,
        "INSERT INTO text_target SELECT f,d,n,b,day,dt,tm,ts FROM typed_source",
    );
    let expected = vec![vec![
        text("0.1"),
        text("1.25"),
        text("12345678901234.123456"),
        text("1"),
        text("2024-02-29"),
        text("2024-02-29 01:02:03.123"),
        text("-12:34:56.78"),
        text("2024-02-28 17:02:03.123"),
    ]];
    assert_eq!(sql(&mut s, "SELECT * FROM text_target").rows, expected);
    sql(
        &mut s,
        "CREATE TABLE string_literals(a TEXT,b TEXT,c VARCHAR(50))",
    );
    sql(
        &mut s,
        "INSERT INTO string_literals VALUES(18446744073709551615,1.230,TRUE)",
    );
    sql(
        &mut s,
        "INSERT INTO string_literals SELECT 0.10000000000000000001,1.230,TRUE",
    );
    assert_eq!(
        sql(&mut s, "SELECT * FROM string_literals").rows,
        vec![
            vec![text("18446744073709551615"), text("1.230"), text("1")],
            vec![text("0.10000000000000000001"), text("1.230"), text("1")],
        ]
    );
    s.execute(
        "INSERT INTO string_literals VALUES(?,?,?)",
        &[
            Cell::Float(1.25),
            Cell::Int(42),
            Cell::Binary(b"x\0y".to_vec()),
        ],
        false,
    )
    .unwrap();
    assert_eq!(
        sql(&mut s, "SELECT c FROM string_literals WHERE a='1.25'").rows,
        vec![vec![text("x\0y")]]
    );
    drop(s);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut s = fixture.session();
    assert_eq!(sql(&mut s, "SELECT * FROM text_target").rows, expected);
}

#[test]
fn insert_literal_errors_keep_character_limits_byte_lengths_and_atomicity() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE TABLE string_bounds(s VARCHAR(20))");
    let bad = "圣诞节快乐Merry Charismas!";
    let error = s
        .execute(
            "INSERT INTO string_bounds VALUES('ok'),(?)",
            &[text(bad)],
            false,
        )
        .unwrap_err();
    assert_eq!((error.code, error.state), (20101, "HY000"));
    assert_eq!(
        error.message,
        format!(
            "internal error: Can't cast '{bad}' to VARCHAR type. Src length 31 is larger than Dest length 20"
        )
    );
    assert!(sql(&mut s, "SELECT s FROM string_bounds").rows.is_empty());
    sql(&mut s, "CREATE TABLE shorten(s VARCHAR(100))");
    let long = "中".repeat(101);
    let error = s
        .execute("INSERT INTO shorten VALUES(?)", &[text(&long)], false)
        .unwrap_err();
    assert_eq!(
        error.message,
        format!(
            "internal error: Can't cast '{}...' to VARCHAR type. Src length 303 is larger than Dest length 100",
            "中".repeat(100)
        )
    );
    sql(&mut s, "BEGIN");
    sql(&mut s, "INSERT INTO string_bounds VALUES('kept')");
    for query in [
        "INSERT INTO string_bounds VALUES('valid'),(X'ff')",
        "INSERT INTO string_bounds SELECT REPEAT('x',21)",
    ] {
        assert!(s.execute(query, &[], false).is_err(), "{query}");
        assert_eq!(
            sql(&mut s, "SELECT s FROM string_bounds").rows,
            vec![vec![text("kept")]]
        );
    }
    sql(&mut s, "ROLLBACK");
    assert!(sql(&mut s, "SELECT s FROM string_bounds").rows.is_empty());
    sql(
        &mut s,
        "CREATE TABLE empty_conversion(j JSON,v VECF32(2),s TEXT)",
    );
    for query in [
        "UPDATE empty_conversion SET s=j",
        "UPDATE empty_conversion SET s=v",
        "INSERT INTO string_bounds SELECT v FROM empty_conversion",
    ] {
        assert!(s.execute(query, &[], false).is_err(), "{query}");
    }
}

#[test]
fn insert_column_counts_are_bound_before_writes_with_one_based_rows() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE TABLE value_counts(a TEXT,b TEXT)");
    for (query, row) in [
        ("INSERT INTO value_counts VALUES('a')", 1),
        ("INSERT INTO value_counts VALUES('a','b'),('c')", 2),
        ("INSERT INTO value_counts VALUES('a','b'),()", 2),
        ("INSERT INTO value_counts VALUES(),('a','b')", 2),
        ("INSERT INTO value_counts SELECT 1 WHERE 1=0", 1),
    ] {
        for prepare in [true, false] {
            let error = s.execute(query, &[], prepare).unwrap_err();
            assert_eq!((error.code, error.state), (1136, "21S01"));
            assert_eq!(
                error.message,
                format!("Column count doesn't match value count at row {row}")
            );
        }
        assert!(sql(&mut s, "SELECT * FROM value_counts").rows.is_empty());
    }
    for prepare in [true, false] {
        let error = s
            .execute("INSERT INTO value_counts(a) VALUES()", &[], prepare)
            .unwrap_err();
        assert_eq!(error.code, 20301);
    }
    sql(&mut s, "INSERT INTO value_counts VALUES(),()");
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM value_counts").rows,
        vec![vec![Cell::Int(2)]]
    );
}

#[test]
fn string_defaults_are_normalized_before_storage_and_alter_backfill() {
    let mut fixture = Fixture::new();
    let mut s = fixture.session();
    assert!(
        s.execute(
            "CREATE TABLE rejected_default(s TEXT DEFAULT 1e999)",
            &[],
            false
        )
        .is_err()
    );
    let wide_integer = "9".repeat(66);
    let wide_decimal = format!("0.{}", "1".repeat(39));
    sql(
        &mut s,
        &format!(
            "CREATE TABLE wide_defaults(i TEXT DEFAULT {wide_integer},d TEXT DEFAULT {wide_decimal})"
        ),
    );
    sql(&mut s, "INSERT INTO wide_defaults VALUES()");
    assert_eq!(
        sql(&mut s, "SELECT * FROM wide_defaults").rows,
        vec![vec![text(&wide_integer), text(&wide_decimal)]]
    );
    sql(
        &mut s,
        "CREATE TABLE string_defaults(a TEXT DEFAULT 1.230,b VARCHAR(30) DEFAULT 18446744073709551615,c CHAR(4) DEFAULT 0.10)",
    );
    sql(&mut s, "INSERT INTO string_defaults VALUES()");
    sql(
        &mut s,
        "ALTER TABLE string_defaults ADD COLUMN d TEXT DEFAULT 0.10000000000000000001",
    );
    let expected = vec![vec![
        text("1.230"),
        text("18446744073709551615"),
        text("0.10"),
        text("0.10000000000000000001"),
    ]];
    assert_eq!(sql(&mut s, "SELECT * FROM string_defaults").rows, expected);
    let before = sql(&mut s, "SHOW CREATE TABLE string_defaults").rows;
    assert!(format!("{before:?}").contains("DEFAULT '1.230'"));
    drop(s);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut s = fixture.session();
    assert_eq!(
        sql(&mut s, "SHOW CREATE TABLE string_defaults").rows,
        before
    );
    assert_eq!(sql(&mut s, "SELECT * FROM string_defaults").rows, expected);
    sql(
        &mut s,
        "UPDATE string_defaults SET a=DEFAULT,b=DEFAULT,c=DEFAULT,d=DEFAULT",
    );
    assert_eq!(sql(&mut s, "SELECT * FROM string_defaults").rows, expected);
}

#[test]
fn column_string_cast_errors_preserve_source_types_and_statement_atomicity() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE cast_source(id INT PRIMARY KEY,src VARCHAR(20),txt TEXT,bin VARBINARY(20),dst CHAR(3),v VARCHAR(3))",
    );
    sql(
        &mut s,
        "INSERT INTO cast_source VALUES(1,'ok','ok',X'6f6b','one','one'),(2,'中文🙂x','中文🙂x',X'61626364','two','two')",
    );
    sql(&mut s, "CREATE TABLE cast_target(s CHAR(3))");
    sql(&mut s, "BEGIN");
    sql(&mut s, "INSERT INTO cast_target VALUES('old')");
    let unchanged = sql(&mut s, "SELECT dst,v FROM cast_source ORDER BY id").rows;
    for (query, params, input, target, length) in [
        (
            "UPDATE cast_source SET dst=src",
            vec![],
            "VARCHAR",
            "CHAR",
            11,
        ),
        (
            "UPDATE cast_source SET v=txt",
            vec![],
            "TEXT",
            "VARCHAR",
            11,
        ),
        (
            "UPDATE cast_source SET dst=bin",
            vec![],
            "VARBINARY",
            "CHAR",
            4,
        ),
        (
            "UPDATE cast_source SET dst=REPLACE(dst,?,?)",
            vec![text("two"), text("中文🙂x")],
            "VARCHAR",
            "CHAR",
            11,
        ),
        (
            "INSERT INTO cast_target SELECT src FROM cast_source",
            vec![],
            "VARCHAR",
            "CHAR",
            11,
        ),
        (
            "INSERT INTO cast_target SELECT txt FROM cast_source",
            vec![],
            "TEXT",
            "CHAR",
            11,
        ),
        (
            "INSERT INTO cast_target SELECT MAX(src) FROM cast_source",
            vec![],
            "VARCHAR",
            "CHAR",
            11,
        ),
        (
            "INSERT INTO cast_target SELECT REPLACE(dst,?,?) FROM cast_source",
            vec![text("two"), text("中文🙂x")],
            "VARCHAR",
            "CHAR",
            11,
        ),
    ] {
        s.execute(query, &[], true).unwrap();
        let error = s.execute(query, &params, false).unwrap_err();
        assert_eq!((error.code, error.state), (20101, "HY000"), "{query}");
        assert_eq!(
            error.message,
            format!(
                "internal error: Can't cast column from {input} type to {target} type because of one or more values in that column. Src length {length} is larger than Dest length 3"
            ),
            "{query}"
        );
        assert_eq!(
            sql(&mut s, "SELECT dst,v FROM cast_source ORDER BY id").rows,
            unchanged
        );
        assert_eq!(
            sql(&mut s, "SELECT s FROM cast_target").rows,
            vec![vec![text("old")]]
        );
    }
    // Row and non-VALUES diagnostics must not change. VALUES constant vectors
    // use formatCastError, distinct from SetInsertValueString for literals.
    for query in [
        "UPDATE cast_source SET dst='four'",
        "UPDATE cast_source SET dst=REPEAT('x',4)",
        "INSERT INTO cast_target SELECT REPEAT('x',4) FROM cast_source",
        "UPDATE cast_source SET dst=CAST(src AS CHAR(3))",
        "UPDATE cast_source SET dst=id+1000",
    ] {
        let error = s.execute(query, &[], false).unwrap_err();
        assert_eq!(error.code, 1406, "{query}: {error:?}");
    }
    let error = s
        .execute("INSERT INTO cast_target VALUES(REPEAT('x',4))", &[], false)
        .unwrap_err();
    assert_eq!((error.code, error.state), (20101, "HY000"));
    assert_eq!(
        error.message,
        "internal error: Can't cast 'xxxx' from VARCHAR type to CHAR type. Src length 4 is larger than Dest length 3"
    );
    let error = s
        .execute("UPDATE cast_source SET dst=?", &[text("four")], false)
        .unwrap_err();
    assert_eq!(error.code, 1406);
    let error = s
        .execute("INSERT INTO cast_target VALUES('four')", &[], false)
        .unwrap_err();
    assert_eq!(error.code, 20101);
    assert!(error.message.contains("Can't cast 'four' to CHAR type."));
    assert_eq!(
        s.execute("UPDATE cast_source SET dst=X'ff'", &[], false)
            .unwrap_err()
            .code,
        1235
    );
    sql(&mut s, "CREATE TABLE wildcard_bounds(id INT,s CHAR(3))");
    assert_eq!(
        s.execute(
            "INSERT INTO wildcard_bounds SELECT *,REPEAT('x',4) FROM (SELECT 1 AS id) AS a",
            &[],
            false,
        )
        .unwrap_err()
        .code,
        1406
    );
    assert_eq!(
        sql(&mut s, "SELECT dst,v FROM cast_source ORDER BY id").rows,
        unchanged
    );
    sql(&mut s, "ROLLBACK");
    assert!(sql(&mut s, "SELECT s FROM cast_target").rows.is_empty());
    sql(&mut s, "UPDATE cast_source SET dst=NULL");
    assert_eq!(
        sql(&mut s, "SELECT dst FROM cast_source").rows,
        vec![vec![Cell::Null], vec![Cell::Null]]
    );
}
