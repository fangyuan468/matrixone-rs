use crate::common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};

#[test]
fn scalar_metrics_preserve_input_precision_and_nulls() {
    let f = Fixture::new();
    let mut s = f.session();
    sql(
        &mut s,
        "CREATE TABLE v(id INT PRIMARY KEY, a VECF32(3), b VECF64(3))",
    );
    sql(
        &mut s,
        "INSERT INTO v VALUES(1,'[0.8166459,0.66616553,0.4886152]','[0.8166459,0.66616553,0.4886152]'),(2,NULL,NULL)",
    );
    let row = sql(
        &mut s,
        "SELECT summation(a),summation(b),l1_norm(a),l2_norm(a),l1_norm(b),l2_norm(b),inner_product(a,a),inner_product(b,b),inner_product(a,b),inner_product(b,a) FROM v WHERE id=1",
    );
    assert_eq!(
        row.rows[0],
        vec![
            Cell::Float(1.9714266657829285),
            Cell::Float(1.9714266299999998),
            Cell::Float(1.9714267253875732),
            Cell::Float(1.161650538444519),
            Cell::Float(1.9714266299999998),
            Cell::Float(1.1616504866000061),
            Cell::Float(-1.3494319915771484),
            Cell::Float(-1.349431853018031),
            Cell::Float(-1.3494319915771484),
            Cell::Float(-1.3494319915771484),
        ]
    );
    let literal = sql(
        &mut s,
        "SELECT inner_product('[1,2,3]','[3,1,2]'),cosine_similarity('[1,2,3]','[3,1,2]'),l1_norm('[1,2,3]')",
    );
    assert_eq!(
        literal.rows[0],
        vec![
            Cell::Float(-11.0),
            Cell::Float(0.7857142686843872),
            Cell::Float(6.0)
        ]
    );
    assert_eq!(literal.columns[0].name, "inner_product([1,2,3], [3,1,2])");
    assert_eq!(literal.columns[0].kind, "vector_metric");
    let distance = sql(
        &mut s,
        "SELECT l2_distance(CAST('[0.1,0.2,0.3,0.4]' AS VECF32(4)),CAST('[0.5,0.5,0.5,0.5]' AS VECF32(4))),l2_distance_sq(CAST('[0.1,0.2,0.3,0.4]' AS VECF32(4)),CAST('[0.5,0.5,0.5,0.5]' AS VECF32(4)))",
    );
    assert_eq!(
        distance.rows[0],
        vec![
            Cell::Float(0.5477225184440613),
            Cell::Float(0.29999998211860657),
        ]
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT l2_distance(CAST('[0,0]' AS VECF32(2)),'[0.5,0.5]')"
        )
        .rows,
        vec![vec![Cell::Float(0.7071067690849304)]]
    );
    let null = sql(
        &mut s,
        "SELECT summation(a),l1_norm(a),l2_norm(b),inner_product(a,b),cosine_similarity(a,b),cosine_distance(a,b) FROM v WHERE id=2",
    );
    assert_eq!(null.rows[0], vec![Cell::Null; 6]);
    let empty = sql(
        &mut s,
        "SELECT cosine_distance(a,b) AS distance FROM v LIMIT 0",
    );
    assert_eq!(
        (
            empty.columns[0].name.as_str(),
            empty.columns[0].kind.as_str()
        ),
        ("distance", "vector_metric")
    );
}

#[test]
fn metrics_filter_order_transaction_restart_and_errors() {
    let mut f = Fixture::new();
    let mut s = f.session();
    sql(
        &mut s,
        "CREATE TABLE v(id INT PRIMARY KEY, tenant INT, embedding VECF32(3))",
    );
    sql(
        &mut s,
        "INSERT INTO v VALUES(1,1,'[1,2,3]'),(2,1,'[2,3,4]'),(3,2,'[9,9,9]'),(4,1,'[0,0,0]')",
    );
    let search = |s: &mut mors_kernel::engine::Session| {
        s.execute(
        "SELECT id,inner_product(embedding,?) AS score FROM v WHERE tenant=1 ORDER BY score,id LIMIT 2",
        &[Cell::Text("[1,1,1]".into())], false).unwrap()
    };
    assert_eq!(
        search(&mut s).rows,
        vec![
            vec![Cell::Int(2), Cell::Float(-9.0)],
            vec![Cell::Int(1), Cell::Float(-6.0)]
        ]
    );
    sql(&mut s, "BEGIN");
    sql(&mut s, "UPDATE v SET embedding='[20,20,20]' WHERE id=1");
    assert_eq!(
        search(&mut s).rows[0],
        vec![Cell::Int(1), Cell::Float(-60.0)]
    );
    sql(&mut s, "ROLLBACK");
    assert_eq!(
        search(&mut s).rows[0],
        vec![Cell::Int(2), Cell::Float(-9.0)]
    );
    let error = s
        .execute(
            "SELECT cosine_similarity(embedding,embedding) FROM v WHERE id=4",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!((error.code, error.state), (20101, "HY000"));
    assert_eq!(
        sql(
            &mut s,
            "SELECT cosine_distance(embedding,embedding) FROM v WHERE id=4"
        )
        .rows,
        vec![vec![Cell::Float(1.0)]]
    );
    assert_eq!(
        s.execute(
            "SELECT inner_product(embedding,'[1,2]') FROM v WHERE id=1",
            &[],
            false
        )
        .unwrap_err()
        .code,
        20101
    );
    assert_eq!(
        s.execute(
            "SELECT inner_product(CAST('[1e200]' AS VECF64(1)),CAST('[1e200]' AS VECF64(1)))",
            &[],
            false
        )
        .unwrap_err()
        .state,
        "22003"
    );
    for (query, message) in [
        (
            "SELECT inner_product(1,1)",
            "invalid argument function inner_product, bad value [BIGINT BIGINT]",
        ),
        (
            "SELECT inner_product(NULL,1)",
            "invalid argument function inner_product, bad value [ANY BIGINT]",
        ),
    ] {
        let error = s.execute(query, &[], false).unwrap_err();
        assert_eq!(
            (error.code, error.state, error.message.as_str()),
            (20203, "HY000", message)
        );
    }
    drop(s);
    f.engine.take();
    f.engine = Some(Engine::open(&f.path).unwrap());
    assert_eq!(
        search(&mut f.session()).rows[0],
        vec![Cell::Int(2), Cell::Float(-9.0)]
    );
}

#[test]
fn normalization_preserves_vector_types_metadata_and_composition() {
    let f = Fixture::new();
    let mut s = f.session();
    sql(
        &mut s,
        "CREATE TABLE v(id INT PRIMARY KEY, a VECF32(3), b VECF64(3))",
    );
    sql(
        &mut s,
        "INSERT INTO v VALUES(1,'[1,2,3]','[1,2,3]'),(2,'[0,0,0]','[0,0,0]'),(3,NULL,NULL)",
    );
    let values = sql(
        &mut s,
        "SELECT normalize_l2(a),normalize_l2(b) FROM v WHERE id=1",
    );
    assert_eq!(
        values.rows[0],
        vec![
            Cell::Vector(vec![0.26726124, 0.5345225, 0.80178374]),
            Cell::Vector64(vec![
                0.2672612419124244,
                0.5345224838248488,
                0.8017837257372732
            ]),
        ]
    );
    assert!(
        values
            .columns
            .iter()
            .all(|col| col.kind == "vector_normalized" && col.dimension == Some(3))
    );
    assert_eq!(
        sql(&mut s, "SELECT normalize_l2(a) FROM v WHERE id=2").rows[0][0],
        Cell::Vector(vec![0.0; 3])
    );
    assert_eq!(
        sql(&mut s, "SELECT normalize_l2(a) FROM v WHERE id=3").rows[0][0],
        Cell::Null
    );
    let literal = sql(&mut s, "SELECT normalize_l2('[1,2,3]'),normalize_l2(NULL)");
    assert!(
        literal
            .columns
            .iter()
            .all(|col| col.dimension == Some(65535))
    );
    assert_eq!(literal.columns[0].name, "normalize_l2([1,2,3])");
    assert_eq!(literal.rows[0][1], Cell::Null);
    assert_eq!(
        sql(
            &mut s,
            "SELECT inner_product(normalize_l2(a),normalize_l2(a)) FROM v WHERE id=1"
        )
        .rows[0][0],
        Cell::Float(-1.0)
    );
    assert_eq!(
        s.execute(
            "SELECT normalize_l2(CAST('[1e200]' AS VECF64(1)))",
            &[],
            false
        )
        .unwrap_err()
        .state,
        "22003"
    );
}

#[test]
fn extreme_cosine_scales_each_operand_and_preserves_zero() {
    let f = Fixture::new();
    let mut s = f.session();
    for (width, large, small, subnormal_square, ordinary) in [
        (32, "1e20", "1e-30", "4e-23", 0.2928932309150696),
        (64, "1e200", "1e-200", "3e-162", 0.29289321881345254),
    ] {
        let v = |x: &str| format!("cast('[{x},0]' as vecf{width}(2))");
        for x in [large, small, subnormal_square, "1"] {
            let a = v(x);
            let b = v(small);
            let q = format!(
                "select cosine_distance({a},{b}),cosine_similarity({b},{a}),cosine_distance({a},'[-1,0]'),cosine_distance('[0,1]',{a}),cosine_distance({a},'[0,0]'),cosine_distance({a},NULL),cosine_distance({a},'[1,1]')"
            );
            assert_eq!(
                sql(&mut s, &q).rows,
                vec![vec![
                    Cell::Float(0.0),
                    Cell::Float(1.0),
                    Cell::Float(2.0),
                    Cell::Float(1.0),
                    Cell::Float(1.0),
                    Cell::Null,
                    Cell::Float(ordinary)
                ]],
                "{q}"
            );
            for expr in [
                format!("cosine_similarity({a},'[0,0]')"),
                format!("cosine_distance({a},'[1]')"),
            ] {
                let err = s
                    .execute(&format!("select {expr}"), &[], false)
                    .unwrap_err();
                assert_eq!((err.code, err.state), (20101, "HY000"));
            }
        }
    }
}
