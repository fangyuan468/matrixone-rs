mod common;

use common::{Fixture, sql};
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
