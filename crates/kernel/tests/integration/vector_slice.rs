use crate::common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};

#[test]
fn slices_keep_precision_support_empty_values_and_compose() {
    let f = Fixture::new();
    let mut s = f.session();
    sql(
        &mut s,
        "CREATE TABLE v(id INT PRIMARY KEY, f VECF32(3), d VECF64(3))",
    );
    sql(
        &mut s,
        "INSERT INTO v VALUES(1,'[-1,2.4,3]','[-1,2.4,3]'),(2,NULL,NULL)",
    );
    let result = sql(
        &mut s,
        "SELECT subvector(f,0),subvector(f,1),subvector(f,2),subvector(f,-1),subvector(f,-4),subvector(f,-2,1),subvector(f,1,0),subvector(d,2) FROM v WHERE id=1",
    );
    assert_eq!(
        result.rows[0],
        vec![
            Cell::Vector(vec![]),
            Cell::Vector(vec![-1., 2.4, 3.]),
            Cell::Vector(vec![2.4, 3.]),
            Cell::Vector(vec![3.]),
            Cell::Vector(vec![]),
            Cell::Vector(vec![2.4]),
            Cell::Vector(vec![]),
            Cell::Vector64(vec![2.4, 3.])
        ]
    );
    assert!(
        result
            .columns
            .iter()
            .all(|c| c.kind == "vector" && c.dimension == Some(65535))
    );
    assert_eq!(result.columns[5].name, "subvector(f, -2, 1)");
    assert_eq!(
        sql(&mut s, "SELECT SUBVECTOR('[1,2,3]',2)").columns[0].name,
        "SUBVECTOR([1,2,3], 2)"
    );
    let nested = sql(
        &mut s,
        "SELECT subvector(subvector(f,4),1),abs(subvector(f,4)),sqrt(subvector(f,4)),subvector(f,4)+subvector(f,4),subvector(f,4)=subvector(f,4),vector_dims(subvector(f,4)),summation(subvector(f,4)),cosine_similarity(subvector(f,4),subvector(f,4)),cosine_distance(subvector(f,4),subvector(f,4)) FROM v WHERE id=1",
    );
    assert_eq!(
        nested.rows[0],
        vec![
            Cell::Vector(vec![]),
            Cell::Vector(vec![]),
            Cell::Vector64(vec![]),
            Cell::Vector(vec![]),
            Cell::Int(1),
            Cell::Int(0),
            Cell::Float(0.),
            Cell::Float(0.),
            Cell::Float(0.)
        ]
    );
    let zeroes = sql(
        &mut s,
        "SELECT summation(subvector(f,4)),l2_distance(subvector(f,4),subvector(f,4)) FROM v WHERE id=1",
    );
    for value in &zeroes.rows[0] {
        let Cell::Float(value) = value else {
            panic!("expected a float")
        };
        assert_eq!(value.to_bits(), 0.0_f64.to_bits());
    }
    let nulls = sql(
        &mut s,
        "SELECT subvector(f,1),subvector(f,NULL),subvector(f,1,NULL),subvector(NULL,1) FROM v WHERE id=2",
    );
    assert_eq!(nulls.rows[0], vec![Cell::Null; 4]);
    let empty = sql(&mut s, "SELECT subvector(f,1) FROM v WHERE id=99");
    assert!(empty.rows.is_empty());
    assert_eq!(empty.columns[0].dimension, Some(65535));
    let parameter = s
        .execute(
            "SELECT subvector(f,?,?) FROM v WHERE id=1",
            &[Cell::Int(-2), Cell::Int(1)],
            false,
        )
        .unwrap();
    assert_eq!(parameter.rows[0][0], Cell::Vector(vec![2.4]));
    for query in [
        "SELECT subvector(f,1.5) FROM v WHERE id=1",
        "SELECT subvector(f,'2') FROM v WHERE id=1",
    ] {
        assert_eq!(sql(&mut s, query).rows[0][0], Cell::Vector(vec![2.4, 3.]));
    }
    assert_eq!(
        sql(
            &mut s,
            "SELECT subvector(f,-9223372036854775808) FROM v WHERE id=1"
        )
        .rows[0][0],
        Cell::Vector(vec![])
    );
    assert!(s.execute("SELECT subvector('[]',1)", &[], false).is_err());
    assert_eq!(
        s.execute("SELECT subvector(f,4)+f FROM v WHERE id=1", &[], false)
            .unwrap_err()
            .code,
        20301
    );
}

#[test]
fn vector_arguments_use_declared_types_and_signed_indices() {
    let f = Fixture::new();
    let mut s = f.session();
    sql(&mut s, "CREATE TABLE v(i INT, a VECF32(3), b VECF64(3))");
    sql(&mut s, "INSERT INTO v VALUES(1,'[1,2,3]','[1,2,3]')");
    for (query, message) in [
        (
            "SELECT vector_dims(1)",
            "invalid argument function vector_dims, bad value [BIGINT]",
        ),
        (
            "SELECT vector_dims(i) FROM v WHERE FALSE",
            "invalid argument function vector_dims, bad value [INT]",
        ),
        (
            "SELECT subvector(a,8,\"a\") FROM v",
            "invalid argument cast to int, bad value a",
        ),
        (
            "SELECT subvector(b,' 1.5 ') FROM v",
            "invalid argument cast to int, bad value 1.5",
        ),
    ] {
        let error = s.execute(query, &[], false).unwrap_err();
        assert_eq!(
            (error.code, error.state, error.message.as_str()),
            (20203, "HY000", message),
            "{query}"
        );
    }
    let error = s
        .execute(
            "SELECT subvector(a,'9223372036854775808') FROM v",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!((error.code, error.state), (1690, "22001"));
    let error = s
        .execute("SELECT vector_dims('invalid')", &[], false)
        .unwrap_err();
    assert_eq!((error.code, error.state), (20101, "HY000"));
    assert_eq!(
        sql(&mut s, "SELECT vector_dims(NULL),vector_dims('[1,2]'),subvector(a,' 0x2 ',1),subvector(b,1.5,'2'),subvector(a,'9223372036854775807'),subvector(b,'-9223372036854775808') FROM v").rows,
        vec![vec![
            Cell::Null, Cell::Int(2), Cell::Vector(vec![2.]), Cell::Vector64(vec![2., 3.]),
            Cell::Vector(vec![]), Cell::Vector64(vec![]),
        ]]
    );
}

fn version(f: &mut Fixture) -> u64 {
    f.engine.take();
    let value = crate::common::physical::format_version(&f.path);
    f.engine = Some(Engine::open(&f.path).unwrap());
    value
}

#[test]
fn variable_vectors_preserve_one_format_through_rollback_and_restart() {
    let mut f = Fixture::new();
    let mut s = f.session();
    sql(
        &mut s,
        "CREATE TABLE v(id INT PRIMARY KEY, f VECF32(3), d VECF64(3))",
    );
    sql(&mut s, "INSERT INTO v VALUES(1,'[1,2,3]','[1,2,3]')");
    assert!(
        s.execute("INSERT INTO v(id,f) VALUES(2,'[1,2]')", &[], false)
            .is_err()
    );
    assert!(
        s.execute("INSERT INTO v(id,f) VALUES(2,'[]')", &[], false)
            .is_err()
    );
    sql(&mut s, "BEGIN");
    sql(
        &mut s,
        "INSERT INTO v(id,f) VALUES(2,subvector(CAST('[1,2,3]' AS VECF32(3)),4))",
    );
    assert_eq!(
        sql(&mut s, "SELECT f FROM v WHERE id=2").rows[0][0],
        Cell::Vector(vec![])
    );
    sql(&mut s, "ROLLBACK");
    drop(s);
    assert_eq!(
        version(&mut f),
        91,
        "rollback must keep the current storage format"
    );
    let mut s = f.session();
    assert!(s.execute("INSERT INTO v(id,f) VALUES(2,CAST('[1,2]' AS VECF32(2))),(1,CAST('[1,2]' AS VECF32(2)))", &[], false).is_err());
    drop(s);
    assert_eq!(
        version(&mut f),
        91,
        "failed batch must keep the current storage format"
    );
    let mut s = f.session();
    sql(
        &mut s,
        "INSERT INTO v(id,f,d) VALUES(2,subvector(CAST('[1,2,3]' AS VECF32(3)),4),CAST('[1,2]' AS VECF32(2))),(3,CAST('[1,2]' AS VECF64(2)),NULL)",
    );
    assert_eq!(
        sql(&mut s, "SELECT f,d FROM v WHERE id=2").rows[0],
        vec![Cell::Vector(vec![]), Cell::Vector64(vec![1., 2.])]
    );
    assert_eq!(
        sql(&mut s, "SELECT f FROM v WHERE id=3").rows[0][0],
        Cell::Vector(vec![1., 2.])
    );
    drop(s);
    assert_eq!(version(&mut f), 91);
    let mut s = f.session();
    assert_eq!(
        sql(&mut s, "SELECT f FROM v WHERE id=2").rows[0][0],
        Cell::Vector(vec![])
    );
    sql(&mut s, "BEGIN");
    sql(&mut s, "UPDATE v SET f=subvector(f,2) WHERE id=1");
    sql(&mut s, "ROLLBACK");
    assert_eq!(
        sql(&mut s, "SELECT f FROM v WHERE id=1").rows[0][0],
        Cell::Vector(vec![1., 2., 3.])
    );
    sql(&mut s, "DELETE FROM v WHERE id>1");
    drop(s);
    assert_eq!(version(&mut f), 91, "storage format must remain unchanged");
}

#[test]
fn read_committed_transaction_accepts_variable_vector() {
    let f = Fixture::new_with_isolation(mors_kernel::engine::TransactionIsolation::ReadCommitted);
    let mut s = f.session();
    sql(&mut s, "CREATE TABLE v(id INT PRIMARY KEY, f VECF32(3))");
    sql(&mut s, "BEGIN");
    sql(
        &mut s,
        "INSERT INTO v(id,f) VALUES(2,subvector(CAST('[1,2,3]' AS VECF32(3)),4))",
    );
    sql(&mut s, "COMMIT");
    assert_eq!(
        sql(&mut s, "SELECT f FROM v WHERE id=2").rows,
        vec![vec![Cell::Vector(vec![])]]
    );
}
