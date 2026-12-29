use crate::common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};

#[test]
fn vector_arithmetic_preserves_precision_nulls_and_metadata() {
    let f = Fixture::new();
    let mut s = f.session();
    sql(
        &mut s,
        "CREATE TABLE v(id INT PRIMARY KEY, a VECF32(3), b VECF64(3))",
    );
    sql(
        &mut s,
        "INSERT INTO v VALUES(1,'[1,2,3]','[1,2,3]'),(2,NULL,NULL),(3,'[16777217,0.1,-2]','[16777217,0.1,-2]')",
    );
    let row = sql(
        &mut s,
        "SELECT a+a,a-a,a*a,a/a,a+2,2*a,(a+a)*2,a/'[1,2,3]' FROM v WHERE id=1",
    );
    assert_eq!(
        row.rows[0],
        vec![
            Cell::Vector(vec![2., 4., 6.]),
            Cell::Vector(vec![0., 0., 0.]),
            Cell::Vector(vec![1., 4., 9.]),
            Cell::Vector(vec![1., 1., 1.]),
            Cell::Vector(vec![3., 4., 5.]),
            Cell::Vector(vec![2., 4., 6.]),
            Cell::Vector(vec![4., 8., 12.]),
            Cell::Vector(vec![1., 1., 1.]),
        ]
    );
    assert!(
        row.columns
            .iter()
            .all(|c| c.kind == "vector" && c.dimension == Some(3))
    );
    assert_eq!(row.columns[0].name, "a + a");
    assert_eq!(
        sql(&mut s, "SELECT a+0.5,0.5*b FROM v WHERE id=1").rows,
        vec![vec![
            Cell::Vector(vec![1.5, 2.5, 3.5]),
            Cell::Vector64(vec![0.5, 1., 1.5])
        ]]
    );
    assert_eq!(
        s.execute("SELECT 0.5-a FROM v", &[], true)
            .unwrap_err()
            .code,
        20203
    );
    let mixed = sql(&mut s, "SELECT a+b,a-b,b-a FROM v WHERE id=3");
    assert_eq!(
        mixed.rows[0],
        vec![
            Cell::Vector64(vec![33554433., 0.20000000149011612, -4.]),
            Cell::Vector64(vec![-1., 0.0000000014901161138336505, 0.]),
            Cell::Vector64(vec![1., -0.0000000014901161138336505, 0.]),
        ]
    );
    assert_eq!(
        sql(&mut s, "SELECT a/3 FROM v WHERE id=3").rows[0][0],
        Cell::Vector(vec![5592405.5, 0.033333335, -0.6666667])
    );
    assert_eq!(
        sql(&mut s, "SELECT a+a FROM v WHERE id=2").rows[0][0],
        Cell::Null
    );
    let empty = sql(&mut s, "SELECT a+a FROM v LIMIT 0");
    assert_eq!(
        (empty.columns[0].kind.as_str(), empty.columns[0].dimension),
        ("vector", Some(3))
    );
    let parameter = s
        .execute(
            "SELECT a+? FROM v WHERE id=1",
            &[Cell::Text("[3,2,1]".into())],
            false,
        )
        .unwrap();
    assert_eq!(parameter.rows[0][0], Cell::Vector(vec![4., 4., 4.]));
    let query = "SELECT a/?,b/?,?/2 FROM v WHERE id=1";
    assert_eq!(s.execute(query, &[], true).unwrap().parameters, 3);
    let divided = s
        .execute(
            query,
            &[
                Cell::Text("[1,2,3]".into()),
                Cell::Text("[1,2,3]".into()),
                Cell::Text("8".into()),
            ],
            false,
        )
        .unwrap();
    assert_eq!(
        divided.rows,
        vec![vec![
            Cell::Vector(vec![1., 1., 1.]),
            Cell::Vector64(vec![1., 1., 1.]),
            Cell::Float(4.)
        ]]
    );
}

#[test]
fn vector_comparison_filter_order_and_typed_dimensions() {
    let f = Fixture::new();
    let mut s = f.session();
    sql(
        &mut s,
        "CREATE TABLE v(id INT PRIMARY KEY, a VECF32(3), b VECF64(3), short VECF32(2))",
    );
    sql(
        &mut s,
        "INSERT INTO v VALUES(1,'[1,2,3]','[1,2,3]','[1,2]'),(2,'[0,0,0]','[0,0,0]','[0,0]'),(3,NULL,NULL,NULL),(4,'[16777217,0.1,-2]','[16777217,0.1,-2]','[1,2]')",
    );
    let row = sql(
        &mut s,
        "SELECT a='[1,2,3]',a!='[1,2,3]',a>short,a=b FROM v WHERE id=1",
    );
    assert_eq!(
        row.rows[0],
        vec![Cell::Int(1), Cell::Int(0), Cell::Int(1), Cell::Int(1)]
    );
    assert_eq!(row.columns[0].name, "a = [1,2,3]");
    assert!(row.columns.iter().all(|c| c.kind == "boolean"));
    assert_eq!(
        sql(&mut s, "SELECT a=b FROM v WHERE id=4").rows[0][0],
        Cell::Int(0)
    );
    assert_eq!(
        sql(&mut s, "SELECT a='[1,2,3]' FROM v WHERE id=3").rows[0][0],
        Cell::Null
    );
    assert_eq!(
        sql(&mut s, "SELECT id FROM v WHERE a>='[1,2,3]' ORDER BY a").rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(4)]]
    );
    let e = s
        .execute("SELECT a>'[1,2]' FROM v WHERE id=1", &[], false)
        .unwrap_err();
    assert_eq!((e.code, e.state), (20301, "HY000"));
}

#[test]
fn vector_errors_are_checked_before_mutation_and_survive_restart() {
    let mut f = Fixture::new();
    let mut s = f.session();
    sql(
        &mut s,
        "CREATE TABLE v(id INT PRIMARY KEY, a VECF32(3), b VECF64(3), short VECF32(2))",
    );
    sql(
        &mut s,
        "INSERT INTO v VALUES(1,'[1,2,3]','[1,2,3]','[1,2]'),(2,'[2,0,2]','[2,0,2]','[2,2]')",
    );
    for (query, code, state) in [
        ("SELECT a+short FROM v WHERE id=1", 20301, "HY000"),
        ("SELECT a+'[1,2]' FROM v WHERE id=1", 20301, "HY000"),
        ("SELECT a/'[1,0,1]' FROM v WHERE id=1", 1365, "22001"),
        ("SELECT a/0 FROM v WHERE id=1", 1365, "22001"),
        ("SELECT 2-a FROM v WHERE id=1", 20203, "HY000"),
        ("SELECT 2/a FROM v WHERE id=1", 20203, "HY000"),
        ("SELECT a/b FROM v WHERE id=1", 20203, "HY000"),
        ("SELECT CAST('[3e38,1,1]' AS VECF32(3))*2", 20101, "HY000"),
        (
            "INSERT INTO v VALUES(3,2-CAST('[1,2,3]' AS VECF32(3)),NULL,NULL)",
            20203,
            "HY000",
        ),
        ("UPDATE v SET a=a/a", 1365, "22001"),
    ] {
        let e = s.execute(query, &[], false).unwrap_err();
        assert_eq!((e.code, e.state), (code, state), "{query}: {e:?}");
    }
    assert_eq!(
        sql(&mut s, "SELECT a FROM v WHERE id=1").rows[0][0],
        Cell::Vector(vec![1., 2., 3.])
    );
    sql(&mut s, "BEGIN");
    sql(&mut s, "UPDATE v SET a=a+2 WHERE id=1");
    sql(&mut s, "ROLLBACK");
    drop(s);
    f.engine.take();
    f.engine = Some(Engine::open(&f.path).unwrap());
    assert_eq!(
        sql(&mut f.session(), "SELECT a FROM v WHERE id=1").rows[0][0],
        Cell::Vector(vec![1., 2., 3.])
    );
}

#[test]
fn vector_sets_align_precision_before_counting_duplicates() {
    let f = Fixture::new();
    let mut s = f.session();
    sql(
        &mut s,
        "CREATE TABLE vs (id INT PRIMARY KEY, a VECF32(2), b VECF64(2))",
    );
    sql(
        &mut s,
        "INSERT INTO vs VALUES (1,'[16777216,0]','[16777217,-0]'),(2,'[16777216,0]','[16777218,0]'),(3,NULL,NULL),(4,NULL,NULL),(5,'[2,1]','[2,2]')",
    );
    let v = Cell::Vector(vec![16777216., 0.]);
    for (q, expected) in [
        (
            "SELECT a FROM vs EXCEPT SELECT b FROM vs",
            vec![vec![Cell::Vector(vec![2., 1.])]],
        ),
        (
            "SELECT b FROM vs INTERSECT SELECT a FROM vs ORDER BY 1",
            vec![vec![Cell::Null], vec![v.clone()]],
        ),
        (
            "SELECT a FROM vs INTERSECT ALL SELECT b FROM vs ORDER BY 1",
            vec![vec![Cell::Null], vec![Cell::Null], vec![v.clone()]],
        ),
        (
            "SELECT b FROM vs WHERE id=1 UNION SELECT a FROM vs WHERE id=2",
            vec![vec![v.clone()]],
        ),
        (
            "SELECT b FROM vs WHERE id=1 UNION ALL SELECT a FROM vs WHERE id=2",
            vec![vec![v.clone()], vec![v]],
        ),
    ] {
        let reply = sql(&mut s, q);
        assert_eq!(reply.rows, expected, "{q}");
        assert_eq!(reply.columns[0].dimension, Some(2));
    }
    sql(&mut s, "INSERT INTO vs VALUES (6,NULL,'[1e300,1]')");
    let err = s
        .execute("SELECT a FROM vs UNION SELECT b FROM vs", &[], false)
        .unwrap_err();
    assert_eq!((err.code, err.state), (1366, "22018"));
    for q in [
        "SELECT min(a) FROM vs",
        "SELECT a FROM vs UNION SELECT CAST('[1]' AS VECF64(1))",
    ] {
        assert_eq!(s.execute(q, &[], false).unwrap_err().code, 1235, "{q}");
    }
}

#[test]
fn vector_limits_and_invalid_columns_keep_specific_errors() {
    let f = Fixture::new();
    let mut s = f.session();
    sql(&mut s, "CREATE TABLE vx(a int)");
    for (q, code, state, msg) in [
        (
            "CREATE TABLE bad(v VECF32(0))",
            1690,
            "22001",
            "data out of range: data type vecf32,  typeLen cannot be less than 1",
        ),
        (
            "CREATE TABLE bad(v VECF64(65536))",
            1690,
            "22001",
            "data out of range: data type vecf64,  typeLen is over the MaxVectorLen : 65535",
        ),
        (
            "CREATE TABLE bad(v VECF64(4097))",
            1235,
            "0A000",
            "vector dimension must be 1..4096",
        ),
        (
            "CREATE TABLE bad(a int primary key,b vecf32(3) primary key)",
            20105,
            "HY000",
            "not supported: VECTOR column 'b' cannot be in primary key",
        ),
        (
            "CREATE TABLE bad(a int primary key,b int primary key)",
            1068,
            "42000",
            "Multiple primary key defined",
        ),
        (
            "SELECT * FROM vx l JOIN vx r ON r.b=l.a",
            20301,
            "HY000",
            "invalid input: column 'r.b' does not exist",
        ),
        (
            "SELECT l.b FROM vx l",
            20301,
            "HY000",
            "invalid input: column b does not exist",
        ),
    ] {
        let err = s.execute(q, &[], false).unwrap_err();
        assert_eq!(
            (err.code, err.state, err.message.as_str()),
            (code, state, msg),
            "{q}"
        );
    }
    sql(&mut s, "CREATE TABLE bad(v VECF64(4096))");
}

#[test]
fn vector_decimal_column_arithmetic_preserves_failed_writes_and_rollback() {
    let f = Fixture::new();
    let mut s = f.session();
    sql(
        &mut s,
        "CREATE TABLE t(id INT PRIMARY KEY, v VECF32(2), d DECIMAL(4,2), wide DECIMAL(19,2))",
    );
    sql(
        &mut s,
        "INSERT INTO t VALUES(1,'[1,2]',0.25,1),(2,'[3,4]',0,1)",
    );
    let before = sql(&mut s, "SELECT v FROM t ORDER BY id").rows;
    for (query, code, state) in [
        ("SELECT d-v FROM t", 20203, "HY000"),
        ("SELECT v+wide FROM t", 1235, "0A000"),
        ("SELECT v/d FROM t", 1365, "22001"),
        ("UPDATE t SET v=v/d", 1365, "22001"),
    ] {
        let err = s.execute(query, &[], false).unwrap_err();
        assert_eq!((err.code, err.state), (code, state), "{query}");
    }
    assert_eq!(sql(&mut s, "SELECT v FROM t ORDER BY id").rows, before);
    sql(&mut s, "BEGIN");
    sql(&mut s, "UPDATE t SET v=v/d WHERE id=1");
    assert_eq!(
        sql(&mut s, "SELECT v FROM t WHERE id=1").rows,
        vec![vec![Cell::Vector(vec![4., 8.])]]
    );
    sql(&mut s, "ROLLBACK");
    assert_eq!(sql(&mut s, "SELECT v FROM t ORDER BY id").rows, before);
}
