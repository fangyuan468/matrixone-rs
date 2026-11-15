mod common;

use common::{Fixture, sql};
use mors_kernel::engine::Cell;

#[test]
fn unary_vectors_handle_precision_null_zero_and_composition() {
    let f = Fixture::new();
    let mut s = f.session();
    sql(
        &mut s,
        "CREATE TABLE v(id INT PRIMARY KEY, a VECF32(3), b VECF64(3))",
    );
    sql(
        &mut s,
        "INSERT INTO v VALUES(1,'[1,2,3]','[1,2,3]'),(2,'[-1,-2,3]','[-1,-2,3]'),(3,NULL,NULL),(4,'[2,3,1e-16]','[2,3,1e-16]'),(5,'[-0.0,0,-0.0]','[-0.0,0,-0.0]')",
    );
    let row = sql(
        &mut s,
        "SELECT abs(a),abs(b),sqrt(a),sqrt(b) FROM v WHERE id=1",
    );
    assert_eq!(row.rows[0][0], Cell::Vector(vec![1., 2., 3.]));
    assert_eq!(row.rows[0][1], Cell::Vector64(vec![1., 2., 3.]));
    let expected = Cell::Vector64(vec![1., 2.0_f64.sqrt(), 3.0_f64.sqrt()]);
    assert_eq!(row.rows[0][2], expected);
    assert_eq!(row.rows[0][3], expected);
    assert_eq!(
        row.columns.iter().map(|c| c.dimension).collect::<Vec<_>>(),
        vec![Some(3), Some(3), Some(65535), Some(65535)]
    );
    assert!(row.columns.iter().all(|c| c.kind == "vector"));
    assert_eq!(row.columns[0].name, "abs(a)");
    assert_eq!(row.columns[2].name, "sqrt(a)");

    let negative = sql(
        &mut s,
        "SELECT abs(a),sqrt(a),sqrt(abs(a)) FROM v WHERE id=2",
    );
    assert_eq!(
        negative.rows[0],
        vec![Cell::Vector(vec![1., 2., 3.]), Cell::Null, expected]
    );
    assert_eq!(
        sql(&mut s, "SELECT abs(a),sqrt(a) FROM v WHERE id=3").rows[0],
        vec![Cell::Null, Cell::Null]
    );
    let precision = sql(&mut s, "SELECT sqrt(a),sqrt(b) FROM v WHERE id=4");
    assert_eq!(
        precision.rows[0][0],
        Cell::Vector64(vec![
            2.0_f64.sqrt(),
            3.0_f64.sqrt(),
            f64::from(1e-16_f32).sqrt()
        ])
    );
    assert_eq!(
        precision.rows[0][1],
        Cell::Vector64(vec![2.0_f64.sqrt(), 3.0_f64.sqrt(), 1e-16_f64.sqrt()])
    );
    let zeros = sql(
        &mut s,
        "SELECT abs(a),abs(b),sqrt(a),sqrt(b) FROM v WHERE id=5",
    );
    for value in &zeros.rows[0] {
        match value {
            Cell::Vector(v) => assert_eq!(
                v.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                vec![(-0.0_f32).to_bits(), 0_f32.to_bits(), (-0.0_f32).to_bits()]
            ),
            Cell::Vector64(v) => assert_eq!(
                v.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                vec![(-0.0_f64).to_bits(), 0_f64.to_bits(), (-0.0_f64).to_bits()]
            ),
            _ => panic!("unexpected zero result: {value:?}"),
        }
    }
    let composed = sql(&mut s, "SELECT a+sqrt(a),sqrt(a)+a FROM v WHERE id=1");
    assert_eq!(
        composed.rows[0],
        vec![Cell::Vector64(vec![2., 2. + 2.0_f64.sqrt(), 3. + 3.0_f64.sqrt()]); 2]
    );
    assert!(composed.columns.iter().all(|c| c.dimension == Some(65535)));
    let empty = sql(&mut s, "SELECT sqrt(a),a+sqrt(a) FROM v WHERE id=99");
    assert!(empty.rows.is_empty());
    assert!(empty.columns.iter().all(|c| c.dimension == Some(65535)));
    let parameter = s
        .execute(
            "SELECT abs(CAST(? AS VECF32(3)))",
            &[Cell::Text("[-1,2,-3]".into())],
            false,
        )
        .unwrap();
    assert_eq!(parameter.rows[0][0], Cell::Vector(vec![1., 2., 3.]));
    let label = sql(&mut s, "SELECT abs(CAST('[-1,-2,3]' AS VECF32(3)))");
    assert_eq!(label.columns[0].name, "abs(cast([-1,-2,3] as vecf32(3)))");
    assert_eq!(sql(&mut s, "SELECT abs(1)").rows, vec![vec![Cell::Int(1)]]);
    assert_eq!(sql(&mut s, "SELECT sqrt(-1)").rows, vec![vec![Cell::Null]]);
    assert_eq!(
        sql(&mut s, "SELECT sqrt(NULL)").rows,
        vec![vec![Cell::Null]]
    );
    assert!(s.execute("SELECT abs('[1,2,3]')", &[], false).is_err());
}

#[test]
fn mixed_precision_metadata_follows_the_wider_operand() {
    let f = Fixture::new();
    let mut s = f.session();
    sql(
        &mut s,
        "CREATE TABLE v(id INT PRIMARY KEY, a VECF32(3), b VECF64(3))",
    );
    let empty = sql(
        &mut s,
        "SELECT a+CAST('[1,2]' AS VECF64(2)),CAST('[1,2]' AS VECF64(2))+a,CAST('[1,2,3,4]' AS VECF32(4))+b,b+CAST('[1,2,3,4]' AS VECF32(4)),a+CAST('[1,2]' AS VECF32(2)),CAST('[1,2]' AS VECF32(2))+a FROM v WHERE id=99",
    );
    assert!(empty.rows.is_empty());
    assert_eq!(
        empty
            .columns
            .iter()
            .map(|c| c.dimension)
            .collect::<Vec<_>>(),
        vec![Some(2), Some(2), Some(3), Some(3), Some(3), Some(2)]
    );
}
