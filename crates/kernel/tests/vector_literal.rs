mod common;

use common::{Fixture, sql};
use mors_kernel::engine::Cell;

#[test]
fn vector_literals_use_target_precision_and_mo_decimal_syntax() {
    let f = Fixture::new();
    let mut session = f.session();
    let reply = sql(
        &mut session,
        "SELECT CAST('[+1,02,3.]' AS VECF32(3)),CAST('[.5,1_0,- 1]' AS VECF64(3)),CAST('[16777217,0,0]' AS VECF32(3)),CAST('[16777217,0,0]' AS VECF64(3))",
    );
    assert_eq!(
        reply.rows[0],
        vec![
            Cell::Vector(vec![1., 2., 3.]),
            Cell::Vector64(vec![0.5, 10., -1.]),
            Cell::Vector(vec![16777216., 0., 0.]),
            Cell::Vector64(vec![16777217., 0., 0.]),
        ]
    );
    let bound = session
        .execute(
            "SELECT subvector(?,2)",
            &[Cell::Text("[+1,02,3.]".into())],
            false,
        )
        .unwrap();
    assert_eq!(bound.rows[0][0], Cell::Vector(vec![2., 3.]));
}

#[test]
fn hexadecimal_literals_round_at_target_precision() {
    let f = Fixture::new();
    let mut session = f.session();
    let reply = sql(
        &mut session,
        "SELECT CAST('[0x1p2,-0x0p0,0x_1.2_0p+1_0]' AS VECF32(3)),\
         CAST('[0x1.000001p0,0x1.000003p0,0x1.00000100000001p0]' AS VECF32(3)),\
         CAST('[0x1.00000000000008p0,0x1.000000000000080001p0,0x1p-1074]' AS VECF64(3))",
    );
    let Cell::Vector(first) = &reply.rows[0][0] else {
        panic!("expected f32 vector")
    };
    assert_eq!(
        first.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
        vec![4f32.to_bits(), (-0f32).to_bits(), 1152f32.to_bits()]
    );
    let Cell::Vector(rounded) = &reply.rows[0][1] else {
        panic!("expected f32 vector")
    };
    assert_eq!(
        rounded.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
        vec![0x3f800000, 0x3f800002, 0x3f800001]
    );
    let Cell::Vector64(wide) = &reply.rows[0][2] else {
        panic!("expected f64 vector")
    };
    assert_eq!(
        wide.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
        vec![0x3ff0000000000000, 0x3ff0000000000001, 1]
    );
}

#[test]
fn hexadecimal_literals_preserve_atomicity_and_reject_invalid_syntax() {
    let f = Fixture::new();
    let mut session = f.session();
    sql(
        &mut session,
        "CREATE TABLE v(id INT PRIMARY KEY, f VECF32(2))",
    );
    sql(&mut session, "INSERT INTO v VALUES(1,'[1,2]')");
    sql(&mut session, "BEGIN");
    sql(&mut session, "UPDATE v SET f='[0x1p2,0x1p-149]' WHERE id=1");
    for input in [
        "0x1",
        "0x.p1",
        "0x__1p0",
        "0x1_p0",
        "0x1p_1",
        "0x1p1_",
        "0x1p999999999999999999",
    ] {
        let query = format!("UPDATE v SET f='[{input},2]' WHERE id=1");
        let error = session.execute(&query, &[], false).unwrap_err();
        assert_eq!((error.code, error.state), (20101, "HY000"), "{input}");
    }
    let value = &sql(&mut session, "SELECT f FROM v WHERE id=1").rows[0][0];
    let Cell::Vector(values) = value else {
        panic!("expected f32 vector")
    };
    assert_eq!(
        values.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
        vec![4f32.to_bits(), 1]
    );
    sql(&mut session, "ROLLBACK");
    assert_eq!(
        sql(&mut session, "SELECT f FROM v WHERE id=1").rows[0][0],
        Cell::Vector(vec![1., 2.])
    );
}

#[test]
fn malformed_literals_and_dimension_errors_do_not_modify_rows() {
    let f = Fixture::new();
    let mut session = f.session();
    sql(
        &mut session,
        "CREATE TABLE v(id INT PRIMARY KEY, f VECF32(3), d VECF64(3))",
    );
    sql(&mut session, "INSERT INTO v VALUES(1,'[1,2,3]','[1,2,3]')");
    for (query, code, message) in [
        (
            "SELECT CAST('[]' AS VECF32(3))",
            20101,
            "internal error: malformed vector input: []",
        ),
        (
            "SELECT CAST('abc' AS VECF64(3))",
            20101,
            "internal error: malformed vector input: abc",
        ),
        (
            "UPDATE v SET f='[1,bad,3]' WHERE id=1",
            20101,
            "internal error: error while casting bad to FLOAT",
        ),
        (
            "UPDATE v SET d='[1,NULL,3]' WHERE id=1",
            20101,
            "internal error: error while casting NULL to DOUBLE",
        ),
        (
            "SELECT CAST('[1,\t2,3]' AS VECF32(3))",
            20101,
            "internal error: error while casting \t2 to FLOAT",
        ),
        (
            "SELECT CAST('[1__0,2,3]' AS VECF32(3))",
            20101,
            "internal error: error while casting 1__0 to FLOAT",
        ),
        (
            "SELECT CAST('[3.5e38,2,3]' AS VECF32(3))",
            20101,
            "internal error: error while casting 3.5e38 to FLOAT",
        ),
        (
            "INSERT INTO v(id,f) VALUES(2,'[1,2]')",
            20301,
            "invalid input: expected vector dimension 3 != actual dimension 2.",
        ),
        (
            "SELECT l2_distance(f,'[1,2]') FROM v WHERE id=1",
            20101,
            "internal error: vector dimension not matched",
        ),
    ] {
        let error = session.execute(query, &[], false).unwrap_err();
        assert_eq!(
            (error.code, error.state, error.message.as_str()),
            (code, "HY000", message),
            "{query}"
        );
    }
    sql(&mut session, "BEGIN");
    sql(&mut session, "UPDATE v SET f='[4,5,6]' WHERE id=1");
    assert!(
        session
            .execute("UPDATE v SET f='[1,2]' WHERE id=1", &[], false)
            .is_err()
    );
    assert_eq!(
        sql(&mut session, "SELECT f FROM v WHERE id=1").rows[0][0],
        Cell::Vector(vec![4., 5., 6.])
    );
    sql(&mut session, "ROLLBACK");
    assert_eq!(
        sql(&mut session, "SELECT f,d FROM v WHERE id=1").rows[0],
        vec![
            Cell::Vector(vec![1., 2., 3.]),
            Cell::Vector64(vec![1., 2., 3.])
        ]
    );
}

#[test]
fn binary_vector_insert_select_and_failed_batch() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE source_vectors(id INT PRIMARY KEY, b BLOB)",
    );
    sql(
        &mut session,
        "INSERT INTO source_vectors VALUES(1,UNHEX('0000803f000000c0'))",
    );
    sql(
        &mut session,
        "CREATE TABLE embeddings(id INT PRIMARY KEY, v VECF32(2), w VECF64(2))",
    );
    sql(
        &mut session,
        "INSERT INTO embeddings(id,v) SELECT id,b FROM source_vectors",
    );
    sql(
        &mut session,
        "INSERT INTO embeddings VALUES(2,CAST(UNHEX('') AS BLOB),UNHEX('000000000000f03f00000000000000c0'))",
    );
    let error = session.execute("INSERT INTO embeddings(id,v) VALUES (3,UNHEX('0000803f000000c0')),(4,UNHEX('0000803f'))", &[], false).unwrap_err();
    assert_eq!(error.code, 20301);
    assert_eq!(
        sql(
            &mut session,
            "SELECT id,HEX(v),HEX(w) FROM embeddings ORDER BY id"
        )
        .rows,
        vec![
            vec![
                Cell::Int(1),
                Cell::Text("0000803f000000c0".into()),
                Cell::Null
            ],
            vec![
                Cell::Int(2),
                Cell::Null,
                Cell::Text("000000000000f03f00000000000000c0".into())
            ],
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT CAST(b AS VECF32(2)) FROM source_vectors"
        )
        .rows,
        vec![vec![Cell::Vector(vec![1., -2.])]]
    );
}
