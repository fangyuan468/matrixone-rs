use crate::common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};

#[test]
fn extrema_bind_untyped_null_as_unsigned_tinyint() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE t(v INT)");
    sql(&mut session, "INSERT INTO t VALUES (NULL)");
    for text in [
        "SELECT MIN(NULL), MAX((NULL)), MIN(v), MAX(v) FROM t",
        "SELECT MIN(NULL), MAX((NULL)), MIN(v), MAX(v) FROM t WHERE v IS NOT NULL",
    ] {
        let prepared = session.execute(text, &[], true).unwrap();
        let result = sql(&mut session, text);
        assert_eq!(result.rows, vec![vec![Cell::Null; 4]]);
        for columns in [&prepared.columns, &result.columns] {
            let kinds: Vec<_> = columns.iter().map(|column| column.kind.as_str()).collect();
            assert_eq!(kinds, ["uint8", "uint8", "int32", "int32"]);
        }
    }
}

#[test]
fn groups_spill_and_preserve_first_seen_order() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE many_groups(g INT,v INT)");
    sql(
        &mut session,
        "INSERT INTO many_groups SELECT result,result FROM generate_series(1,15001,1) g",
    );
    let rows = sql(
        &mut session,
        "SELECT g,COUNT(DISTINCT v) FROM many_groups GROUP BY g",
    )
    .rows;
    assert_eq!(rows.len(), 15_001);
    for (index, row) in rows.into_iter().enumerate() {
        assert_eq!(row, vec![Cell::Int(index as i64 + 1), Cell::Int(1)]);
    }
    let rows = sql(&mut session, "SELECT g,SUM(v) FROM many_groups GROUP BY g").rows;
    assert_eq!(rows.len(), 15_001);
    for (index, row) in rows.into_iter().enumerate() {
        assert_eq!(
            row,
            vec![Cell::Int(index as i64 + 1), Cell::Int(index as i64 + 1)]
        );
    }
    assert_eq!(
        sql(
            &mut session,
            "SELECT g,SUM(v),AVG(v),MIN(v),MAX(v),COUNT(v),COUNT(*) FROM many_groups \
             GROUP BY g HAVING g<=2 ORDER BY g",
        )
        .rows,
        vec![
            vec![
                Cell::Int(1),
                Cell::Int(1),
                Cell::Float(1.0),
                Cell::Int(1),
                Cell::Int(1),
                Cell::Int(1),
                Cell::Int(1),
            ],
            vec![
                Cell::Int(2),
                Cell::Int(2),
                Cell::Float(2.0),
                Cell::Int(2),
                Cell::Int(2),
                Cell::Int(1),
                Cell::Int(1),
            ],
        ]
    );
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM many_groups").rows,
        vec![vec![Cell::Int(15_001)]]
    );
}

#[test]
fn partial_groups_merge_repeated_keys_across_spill_runs() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE partial_groups(g INT,v INT)");
    sql(
        &mut session,
        "INSERT INTO partial_groups SELECT result,result FROM generate_series(1,15001,1) g",
    );
    sql(
        &mut session,
        "INSERT INTO partial_groups VALUES(1,10),(2,20),(1,NULL)",
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT g,SUM(v),AVG(v),COUNT(v),COUNT(*) FROM partial_groups \
             GROUP BY g HAVING g<=2 ORDER BY g",
        )
        .rows,
        vec![
            vec![
                Cell::Int(1),
                Cell::Int(11),
                Cell::Float(5.5),
                Cell::Int(2),
                Cell::Int(3),
            ],
            vec![
                Cell::Int(2),
                Cell::Int(22),
                Cell::Float(11.0),
                Cell::Int(2),
                Cell::Int(2),
            ],
        ]
    );
}

#[test]
fn partial_groups_preserve_row_by_row_overflow_semantics() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    let maximum_i = i64::MAX;
    let maximum_38 = "9".repeat(38);
    let maximum_65 = "9".repeat(65);
    sql(
        &mut session,
        "CREATE TABLE partial_overflow(\
         g BIGINT,i BIGINT,d DECIMAL(38,0),e DECIMAL(65,0))",
    );
    sql(
        &mut session,
        &format!(
            "INSERT INTO partial_overflow VALUES\
             (1,{maximum_i},0,0),(2,-{maximum_i},0,0),\
             (3,0,{maximum_38},{maximum_65}),\
             (4,0,-{maximum_38},-{maximum_65})"
        ),
    );
    for start in [1, 4001, 8001, 12001] {
        sql(
            &mut session,
            &format!(
                "INSERT INTO partial_overflow SELECT result,0,0,0 FROM \
                 generate_series({start},{},1) g",
                start + 3999
            ),
        );
    }
    sql(
        &mut session,
        "INSERT INTO partial_overflow VALUES(1,1,0,0),(1,-1,0,0)",
    );
    sql(
        &mut session,
        &format!(
            "INSERT INTO partial_overflow VALUES\
             (2,{maximum_i},0,0),(2,{maximum_i},0,0)"
        ),
    );
    sql(
        &mut session,
        "INSERT INTO partial_overflow VALUES(3,0,1,1),(3,0,-1,-1)",
    );
    sql(
        &mut session,
        &format!(
            "INSERT INTO partial_overflow VALUES\
             (4,0,{maximum_38},{maximum_65}),\
             (4,0,{maximum_38},{maximum_65})"
        ),
    );
    for column in ["i", "d", "e"] {
        for group in 1..=4 {
            let direct = session.execute(
                &format!("SELECT SUM({column}) FROM partial_overflow WHERE g={group}"),
                &[],
                false,
            );
            let grouped = session.execute(
                &format!(
                    "SELECT g,SUM({column}) FROM partial_overflow \
                     WHERE g={group} OR g>4 GROUP BY g HAVING g={group}"
                ),
                &[],
                false,
            );
            let should_overflow = (column == "i" && group == 1) || (column != "i" && group == 3);
            match (direct, grouped) {
                (Ok(direct), Ok(grouped)) => {
                    assert!(!should_overflow);
                    assert_eq!(grouped.rows[0][0], Cell::Int(group));
                    assert_eq!(grouped.rows[0][1], direct.rows[0][0]);
                }
                (Err(direct), Err(grouped)) => {
                    assert!(should_overflow);
                    assert_eq!(grouped.code, direct.code);
                }
                (direct, grouped) => panic!(
                    "{column} group {group} changed overflow behavior: \
                     direct={direct:?}, grouped={grouped:?}"
                ),
            }
        }
    }
}

#[test]
fn primary_prefix_groups_stream_through_having_without_retaining_all_groups() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE order_lines(order_id INT,line_id INT,quantity INT,PRIMARY KEY(order_id,line_id))",
    );
    sql(
        &mut session,
        "INSERT INTO order_lines SELECT result,1,CASE WHEN result=7001 THEN 20 ELSE 0 END FROM generate_series(1,7001,1) g",
    );
    sql(&mut session, "INSERT INTO order_lines VALUES(7001,2,0)");
    assert_eq!(
        sql(
            &mut session,
            "SELECT COUNT(*) FROM (SELECT order_id FROM order_lines GROUP BY order_id HAVING SUM(quantity)>10) q",
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
}

#[test]
fn group_concat_aggregates_rows_nulls_distinct_tuples_and_nested_expansion() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE c(g INT, a VARCHAR(10), b VARCHAR(10))",
    );
    assert_eq!(
        sql(&mut session, "SELECT GROUP_CONCAT(a,b) FROM c").rows,
        vec![vec![Cell::Null]]
    );
    sql(
        &mut session,
        "INSERT INTO c VALUES (1,'a','bc'),(1,'ab','c'),(1,'a','bc'),(1,NULL,'x'),(2,NULL,NULL),(3,'',''),(3,'','')",
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT g,GROUP_CONCAT(DISTINCT a,b SEPARATOR '|') FROM c GROUP BY g ORDER BY g"
        )
        .rows,
        vec![
            vec![Cell::Int(1), Cell::Text("abc|abc".into())],
            vec![Cell::Int(2), Cell::Null],
            vec![Cell::Int(3), Cell::Text("".into())]
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT REPEAT(GROUP_CONCAT('a','b'),2),GROUP_CONCAT(1.20),GROUP_CONCAT(NULL)"
        )
        .rows,
        vec![vec![
            Cell::Text("abab".into()),
            Cell::Text("1.20".into()),
            Cell::Null
        ]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT GROUP_CONCAT(a SEPARATOR ':') FROM c WHERE g=3"
        )
        .rows,
        vec![vec![Cell::Text(":".into())]]
    );
    for text in [
        "SELECT GROUP_CONCAT(a ORDER BY a) FROM c",
        "SELECT GROUP_CONCAT(*) FROM c",
        "SELECT GROUP_CONCAT(MAX(a)) FROM c",
        "CREATE VIEW invalid_cv AS SELECT GROUP_CONCAT(MAX(a)) AS x FROM c",
    ] {
        assert!(
            session.execute(text, &[], false).is_err(),
            "accepted {text}"
        );
    }
    sql(
        &mut session,
        "CREATE VIEW cv AS SELECT GROUP_CONCAT(a) AS x FROM c",
    );
    assert_eq!(
        sql(&mut session, "SELECT x FROM cv").rows,
        sql(&mut session, "SELECT GROUP_CONCAT(a) FROM c").rows
    );
    assert!(
        session
            .execute(
                "SELECT GROUP_CONCAT(REPEAT('a',60000)) FROM generate_series(1,80) g",
                &[],
                false
            )
            .is_err()
    );
    assert!(
        session
            .execute(
                "SELECT GROUP_CONCAT(CONCAT(REPEAT('a',65535),'b'))",
                &[],
                false
            )
            .is_err()
    );
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM c").rows,
        vec![vec![Cell::Int(7)]]
    );
}

#[test]
fn numeric_aggregates_bind_types_and_handle_empty_groups_and_distinct() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE n(g INT, i INT, u INT UNSIGNED, f DOUBLE, d DECIMAL(10,2))",
    );
    let empty = sql(
        &mut session,
        "SELECT SUM(i), AVG(i), SUM(u), AVG(u), SUM(f), AVG(f), SUM(d), AVG(d) FROM n",
    );
    assert_eq!(empty.rows, vec![vec![Cell::Null; 8]]);
    assert_eq!(
        empty
            .columns
            .iter()
            .map(|c| c.kind.as_str())
            .collect::<Vec<_>>(),
        vec![
            "int", "float", "uint64", "float", "float", "float", "decimal", "decimal"
        ]
    );
    assert_eq!(
        (empty.columns[6].length, empty.columns[6].scale),
        (Some(38), Some(2))
    );
    assert_eq!(
        (empty.columns[7].length, empty.columns[7].scale),
        (Some(38), Some(8))
    );
    let nulls = sql(
        &mut session,
        "SELECT SUM(NULL), AVG(NULL), SUM(1.2), AVG(1.2)",
    );
    assert_eq!(
        nulls.rows,
        vec![vec![
            Cell::Null,
            Cell::Null,
            Cell::Decimal("1.2".into()),
            Cell::Decimal("1.2000000".into())
        ]]
    );
    assert_eq!(nulls.columns[0].kind, "int");
    assert_eq!(nulls.columns[1].kind, "float");
    assert_eq!(nulls.columns[0].name, "SUM(null)");
    assert_eq!(nulls.columns[1].name, "AVG(null)");
    sql(
        &mut session,
        "INSERT INTO n VALUES (1,1,1,1.25,0.01),(1,2,2,2.25,0.02),(1,2,2,2.25,0.02),(2,NULL,NULL,NULL,NULL)",
    );
    let result = sql(
        &mut session,
        "SELECT g,SUM(i),AVG(i),SUM(DISTINCT u),AVG(DISTINCT u),SUM(f),AVG(f),SUM(d),AVG(d) FROM n GROUP BY g HAVING COUNT(*)>0 ORDER BY g",
    );
    assert_eq!(result.columns[3].name, "SUM(distinct u)");
    assert_eq!(
        result.rows,
        vec![
            vec![
                Cell::Int(1),
                Cell::Int(5),
                Cell::Float(5.0 / 3.0),
                Cell::UInt(3),
                Cell::Float(1.5),
                Cell::Float(5.75),
                Cell::Float(5.75 / 3.0),
                Cell::Decimal("0.05".into()),
                Cell::Decimal("0.01666667".into())
            ],
            vec![
                Cell::Int(2),
                Cell::Null,
                Cell::Null,
                Cell::Null,
                Cell::Null,
                Cell::Null,
                Cell::Null,
                Cell::Null,
                Cell::Null
            ],
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT SUM(i+1),AVG(i) FROM n HAVING AVG(i)>1"
        )
        .rows,
        vec![vec![Cell::Int(8), Cell::Float(5.0 / 3.0)]]
    );
    assert_eq!(
        session
            .execute("SELECT SUM(i),AVG(i) FROM n WHERE i>?", &[], true)
            .unwrap()
            .columns
            .len(),
        2
    );
    assert_eq!(
        session
            .execute(
                "SELECT SUM(i),AVG(i) FROM n WHERE i>?",
                &[Cell::Int(1)],
                false
            )
            .unwrap()
            .rows,
        vec![vec![Cell::Int(4), Cell::Float(2.0)]]
    );
}

#[test]
fn compiled_decimal_arguments_match_staged_scalar_evaluation() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE compiled_arguments(g INT,d DECIMAL(15,4),e DECIMAL(15,4))",
    );
    sql(
        &mut session,
        "INSERT INTO compiled_arguments VALUES\
         (1,1.2500,0.5000),(1,-2.5000,0.2500),(1,NULL,2.0000),\
         (2,3.7500,0.1250),(2,0.0000,1.0000)",
    );
    let direct = sql(
        &mut session,
        "SELECT g,SUM(d*(1-e)),AVG(d+e),SUM(d/(1+e)),\
         SUM(d*(1-e)*(1+e)),AVG((1-e)*(1+e)) \
         FROM compiled_arguments GROUP BY g ORDER BY g",
    );
    let staged = sql(
        &mut session,
        "SELECT g,SUM(product),AVG(total),SUM(ratio),SUM(nested),AVG(factor) FROM (\
         SELECT g,d*(1-e) AS product,d+e AS total,d/(1+e) AS ratio,\
         d*(1-e)*(1+e) AS nested,(1-e)*(1+e) AS factor FROM compiled_arguments\
         ) evaluated GROUP BY g ORDER BY g",
    );
    assert_eq!(direct.rows, staged.rows);
    for (left, right) in direct.columns.iter().zip(&staged.columns) {
        assert_eq!((left.length, left.scale), (right.length, right.scale));
    }

    sql(
        &mut session,
        "CREATE TABLE compiled_wide(g INT,d DECIMAL(65,20),e DECIMAL(15,4))",
    );
    sql(
        &mut session,
        "INSERT INTO compiled_wide VALUES\
         (1,1234567890123456789012345678901234567890.00000000000000000000,0.5000),\
         (1,-1234567890123456789012345678901234567890.00000000000000000000,0.2500)",
    );
    let direct = sql(
        &mut session,
        "SELECT g,SUM(d*(1-e)),AVG(d+e) FROM compiled_wide GROUP BY g",
    );
    let staged = sql(
        &mut session,
        "SELECT g,SUM(product),AVG(total) FROM (\
         SELECT g,d*(1-e) AS product,d+e AS total FROM compiled_wide\
         ) evaluated GROUP BY g",
    );
    assert_eq!(direct.rows, staged.rows);
}

#[test]
fn compiled_decimal_literal_operands_keep_exact_values() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE decimal_operands(id INT,d DECIMAL(20,2))",
    );
    sql(
        &mut session,
        "INSERT INTO decimal_operands VALUES (1,NULL),(2,9007199254740993.25)",
    );
    let query = "SELECT ANY_VALUE(d+0.25),ANY_VALUE(0.25+d),\
                 ANY_VALUE(d+(-0.25)) FROM decimal_operands WHERE id>?";
    session.execute(query, &[], true).unwrap();
    let expected = vec![vec![
        Cell::Decimal("9007199254740993.50".into()),
        Cell::Decimal("9007199254740993.50".into()),
        Cell::Decimal("9007199254740993.00".into()),
    ]];
    assert_eq!(
        session.execute(query, &[Cell::Int(0)], false).unwrap().rows,
        expected
    );
    assert_eq!(
        session.execute(query, &[Cell::Int(2)], false).unwrap().rows,
        vec![vec![Cell::Null; 3]]
    );
    assert_eq!(
        session.execute(query, &[Cell::Int(1)], false).unwrap().rows,
        expected
    );
    let direct = sql(
        &mut session,
        "SELECT SUM(d+0.25),AVG(0.25+d) FROM decimal_operands",
    );
    let staged = sql(
        &mut session,
        "SELECT SUM(a),AVG(b) FROM \
         (SELECT d+0.25 AS a,0.25+d AS b FROM decimal_operands) evaluated",
    );
    assert_eq!(direct.rows, staged.rows);
    let direct_float = sql(
        &mut session,
        "SELECT ANY_VALUE(d+2.5e-1) FROM decimal_operands",
    );
    let staged_float = sql(
        &mut session,
        "SELECT ANY_VALUE(a) FROM \
         (SELECT d+2.5e-1 AS a FROM decimal_operands) evaluated",
    );
    assert_eq!(direct_float.rows, staged_float.rows);
}

#[test]
fn numeric_aggregates_reject_overflow_and_invalid_types_in_queries_and_views() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE lim(i BIGINT, u BIGINT UNSIGNED, d DECIMAL(38,0), s VARCHAR(10), b BOOL)",
    );
    for text in [
        "SELECT SUM(s) FROM lim",
        "SELECT AVG(b) FROM lim",
        "SELECT SUM(true)",
        "SELECT AVG(1=1)",
        "SELECT SUM(*) FROM lim",
        "SELECT SUM(AVG(i)) FROM lim",
        "CREATE VIEW invalid_v AS SELECT SUM(s) AS s FROM lim",
    ] {
        assert!(
            session.execute(text, &[], false).is_err(),
            "accepted {text}"
        );
    }
    sql(&mut session, "CREATE VIEW v AS SELECT SUM(i) AS s FROM lim");
    assert_eq!(
        sql(&mut session, "SELECT s FROM v").rows,
        vec![vec![Cell::Null]]
    );
    sql(
        &mut session,
        "INSERT INTO lim VALUES (9223372036854775807,18446744073709551615,99999999999999999999999999999999999999,'a',true),(1,1,1,'b',false)",
    );
    for text in [
        "SELECT SUM(i) FROM lim",
        "SELECT AVG(i) FROM lim",
        "SELECT SUM(u) FROM lim",
        "SELECT AVG(u) FROM lim",
        "SELECT SUM(d) FROM lim",
        "SELECT s FROM v",
    ] {
        assert!(
            session.execute(text, &[], false).is_err(),
            "overflow accepted: {text}"
        );
    }
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM lim").rows,
        vec![vec![Cell::Int(2)]]
    );
}

#[test]
fn empty_null_filtered_and_distinct_aggregates() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE t (a BIGINT, s TEXT)");
    assert_eq!(
        sql(
            &mut session,
            "SELECT count(*), count(a), min(a), max(s) FROM t"
        )
        .rows,
        vec![vec![Cell::Int(0), Cell::Int(0), Cell::Null, Cell::Null]]
    );
    assert_eq!(
        sql(&mut session, "SELECT count(NULL), count(1), min(2)").rows,
        vec![vec![Cell::Int(0), Cell::Int(1), Cell::Int(2)]]
    );
    sql(
        &mut session,
        "INSERT INTO t VALUES (1, 'b'), (1, 'a'), (2, NULL), (NULL, 'c')",
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT count(*), count(a), count(DISTINCT a), min(a), max(a), min(s), max(s) FROM t"
        )
        .rows,
        vec![vec![
            Cell::Int(4),
            Cell::Int(3),
            Cell::Int(2),
            Cell::Int(1),
            Cell::Int(2),
            Cell::Text("a".into()),
            Cell::Text("c".into())
        ]]
    );
    assert_eq!(
        sql(&mut session, "SELECT count(*) FROM t WHERE a = 9").rows,
        vec![vec![Cell::Int(0)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT count(*) FROM t WHERE a = 1").rows,
        vec![vec![Cell::Int(2)]]
    );
    assert!(
        sql(&mut session, "SELECT count(*) FROM t LIMIT 0")
            .rows
            .is_empty()
    );
}

#[test]
fn grouping_having_expressions_and_ordering_share_the_scalar_path() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE t (g BIGINT, a BIGINT)");
    assert!(
        sql(&mut session, "SELECT g, count(*) FROM t GROUP BY g")
            .rows
            .is_empty()
    );
    sql(
        &mut session,
        "INSERT INTO t VALUES (1, 5), (1, 5), (1, NULL), (2, 8), (NULL, 9), (NULL, 4)",
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT g, count(*) FROM t GROUP BY g ORDER BY 2 DESC LIMIT 1"
        )
        .rows,
        vec![vec![Cell::Int(1), Cell::Int(3)]]
    );
    assert_eq!(sql(&mut session, "SELECT g, count(DISTINCT a) AS n, max(a) - min(a) AS spread FROM t GROUP BY g HAVING count(*) > 1 ORDER BY n DESC, spread DESC").rows,
        vec![vec![Cell::Null, Cell::Int(2), Cell::Int(5)], vec![Cell::Int(1), Cell::Int(1), Cell::Int(0)]]);
    assert_eq!(
        sql(
            &mut session,
            "SELECT g + 1 AS x, count(*) FROM t GROUP BY x ORDER BY x"
        )
        .rows,
        vec![
            vec![Cell::Null, Cell::Int(2)],
            vec![Cell::Int(2), Cell::Int(3)],
            vec![Cell::Int(3), Cell::Int(1)]
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT g, count(*) FROM t GROUP BY 1 ORDER BY g DESC LIMIT 1"
        )
        .rows,
        vec![vec![Cell::Int(2), Cell::Int(1)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT g FROM t GROUP BY g ORDER BY g").rows,
        vec![vec![Cell::Null], vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );
    assert!(
        sql(&mut session, "SELECT count(*) FROM t HAVING count(*) < 1")
            .rows
            .is_empty()
    );
}

#[test]
fn having_and_order_by_share_select_alias_binding() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE t (a BIGINT, b BIGINT, c BIGINT)",
    );
    sql(&mut session, "INSERT INTO t (a,b) VALUES (1,2),(1,3),(2,5)");
    assert_eq!(
        sql(
            &mut session,
            "SELECT a, SUM(b) AS total, COUNT(*) AS n FROM t GROUP BY a HAVING total > 4 AND n > 1 ORDER BY a+total+n",
        )
        .rows,
        vec![vec![Cell::Int(1), Cell::Int(5), Cell::Int(2)]]
    );
    let reply = sql(
        &mut session,
        "SELECT a,0.1*0+1 AS r2,SUM(1) AS r1 FROM t WHERE a=1 GROUP BY a HAVING r1>1 AND r2=1 ORDER BY a+r2+r1",
    );
    assert_eq!(reply.rows.len(), 1);
    assert_eq!(reply.rows[0][0], Cell::Int(1));
    assert_eq!(reply.rows[0][2], Cell::Int(2));
    assert_eq!(
        sql(
            &mut session,
            "SELECT SUM(a)*SUM(b) AS d FROM t WHERE a=1 GROUP BY c HAVING d > 0",
        )
        .rows,
        vec![vec![Cell::Int(10)]]
    );
    let query = "SELECT a,SUM(b) AS total FROM t GROUP BY a HAVING total > ? ORDER BY a+total";
    assert_eq!(session.execute(query, &[], true).unwrap().columns.len(), 2);
    assert_eq!(
        session.execute(query, &[Cell::Int(4)], false).unwrap().rows,
        vec![
            vec![Cell::Int(1), Cell::Int(5)],
            vec![Cell::Int(2), Cell::Int(5)]
        ]
    );
    sql(&mut session, "CREATE TABLE s (b BIGINT, x BIGINT)");
    sql(&mut session, "INSERT INTO s VALUES (1,100),(2,1),(2,1)");
    assert_eq!(
        sql(
            &mut session,
            "SELECT b AS x,SUM(x) AS total FROM s GROUP BY b ORDER BY total+x",
        )
        .rows,
        vec![
            vec![Cell::Int(2), Cell::Int(2)],
            vec![Cell::Int(1), Cell::Int(100)]
        ]
    );
    let error = session
        .execute(
            "SELECT b AS a,SUM(a) FROM t GROUP BY b HAVING a=1",
            &[],
            false,
        )
        .unwrap_err();
    assert!(error.message.contains("t.a"), "{}", error.message);
    let error = session
        .execute(
            "SELECT a AS x,SUM(b) AS x FROM t GROUP BY a ORDER BY x",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!(error.code, 20301);
    assert_eq!(
        error.message,
        "invalid input: Column 'x' in order clause is ambiguous"
    );
}

#[test]
fn prepare_parameters_and_invalid_shapes_bind_even_for_empty_input() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE t (a BIGINT)");
    let prepared = session
        .execute("SELECT count(?) AS n FROM t WHERE a > ?", &[], true)
        .unwrap();
    assert_eq!(prepared.parameters, 2);
    assert_eq!(prepared.columns[0].kind, "int");
    let window_count = "SELECT count(*) OVER () FROM t";
    let prepared_window = session.execute(window_count, &[], true).unwrap();
    assert_eq!(prepared_window.columns[0].kind, "int");
    assert!(sql(&mut session, window_count).rows.is_empty());
    sql(&mut session, "INSERT INTO t VALUES (1), (2), (NULL)");
    assert_eq!(
        sql(&mut session, window_count).rows,
        vec![vec![Cell::Int(3)]; 3]
    );
    assert_eq!(
        session
            .execute(
                "SELECT count(?) FROM t WHERE a > ?",
                &[Cell::Int(5), Cell::Int(1)],
                false
            )
            .unwrap()
            .rows,
        vec![vec![Cell::Int(1)]]
    );
    for text in [
        "SELECT a, count(*) FROM t",
        "SELECT count(a, a) FROM t",
        "SELECT min(*) FROM t",
        "SELECT count(DISTINCT *) FROM t",
        "SELECT count(count(a)) FROM t",
        "SELECT count(*) FROM t WHERE count(*) > 0",
        "SELECT count(a, a) OVER () FROM t",
        "SELECT a FROM t GROUP BY count(*)",
        "SELECT count(*) FILTER (WHERE a > 0) FROM t",
        "SELECT __mors_group_0, count(*) FROM t",
        "SELECT count(*) FROM t ORDER BY a LIMIT 0",
        "SELECT count(ALL *) FROM t",
    ] {
        assert!(
            session.execute(text, &[], false).is_err(),
            "accepted {text}"
        );
        assert!(session.execute(text, &[], true).is_err(), "prepared {text}");
    }
    for text in [
        "SELECT a, count(*) FROM t GROUP BY ?",
        "SELECT count(*) FROM t ORDER BY ?",
    ] {
        assert!(session.execute(text, &[], true).is_err());
        assert!(session.execute(text, &[Cell::Int(1)], false).is_err());
    }
    sql(
        &mut session,
        "CREATE VIEW grouped AS SELECT a FROM t GROUP BY a",
    );
    assert_eq!(
        sql(&mut session, "SELECT a FROM grouped ORDER BY a").rows,
        sql(&mut session, "SELECT a FROM t GROUP BY a ORDER BY a").rows
    );
    sql(
        &mut session,
        "CREATE VIEW counts AS SELECT count(*) AS n FROM t",
    );
    assert_eq!(
        sql(&mut session, "SELECT n FROM counts").rows,
        vec![vec![Cell::Int(3)]]
    );
}

#[test]
fn grouping_float_zero_and_transaction_restart_visibility() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE t (g DOUBLE)");
    sql(
        &mut session,
        "INSERT INTO t VALUES (0.0), (-0.0), (1.0), (NULL)",
    );
    assert_eq!(
        sql(&mut session, "SELECT count(DISTINCT g) FROM t").rows,
        vec![vec![Cell::Int(2)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT count(*) AS n FROM t GROUP BY g ORDER BY n DESC"
        )
        .rows,
        vec![vec![Cell::Int(2)], vec![Cell::Int(1)], vec![Cell::Int(1)]]
    );
    sql(&mut session, "BEGIN");
    sql(&mut session, "INSERT INTO t VALUES (5.0)");
    assert_eq!(
        sql(&mut session, "SELECT count(*) FROM t").rows,
        vec![vec![Cell::Int(5)]]
    );
    sql(&mut session, "ROLLBACK");
    assert_eq!(
        sql(&mut session, "SELECT count(*) FROM t").rows,
        vec![vec![Cell::Int(4)]]
    );
    drop(session);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    assert_eq!(
        sql(&mut fixture.session(), "SELECT count(*) FROM t").rows,
        vec![vec![Cell::Int(4)]]
    );
}

#[test]
fn aggregation_obeys_table_and_view_authorization_and_revocation() {
    verify_aggregate_permissions(Fixture::new(), false);
    verify_aggregate_permissions(
        Fixture::new_with_isolation(mors_kernel::engine::TransactionIsolation::Snapshot),
        true,
    );
}

fn verify_aggregate_permissions(fixture: Fixture, column: bool) {
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = fixture.session();
    for statement in [
        "CREATE DATABASE d",
        "CREATE TABLE d.t (id BIGINT)",
        "INSERT INTO d.t VALUES (4), (8)",
        "CREATE VIEW d.v AS SELECT id FROM d.t",
        "CREATE ROLE reader",
        "CREATE USER actor IDENTIFIED BY 'synthetic' DEFAULT ROLE reader",
    ] {
        sql(&mut admin, statement);
    }
    let identity = engine
        .internal_account_user("sys", "actor", None)
        .unwrap()
        .unwrap();
    let mut actor = engine.session_for_user(identity.session).unwrap();
    assert!(
        actor
            .execute("SELECT count(*) FROM d.t", &[], false)
            .is_err()
    );
    assert!(
        actor
            .execute("SELECT count(*) FROM d.t", &[], true)
            .is_err()
    );
    let analyze = "EXPLAIN ANALYZE SELECT count(*) FROM d.t";
    for prepare in [false, true] {
        assert!(actor.execute(analyze, &[], prepare).is_err());
    }
    sql(&mut admin, "GRANT SELECT ON TABLE d.t TO reader");
    if column {
        sql(&mut actor, analyze);
    }
    assert_eq!(
        sql(&mut actor, "SELECT count(*) FROM d.t").rows,
        vec![vec![Cell::Int(2)]]
    );
    assert!(
        actor
            .execute("SELECT count(*) FROM d.v", &[], false)
            .is_err()
    );
    sql(&mut admin, "GRANT SELECT ON VIEW d.v TO reader");
    assert_eq!(
        sql(&mut actor, "SELECT count(*), min(id) FROM d.v").rows,
        vec![vec![Cell::Int(2), Cell::Int(4)]]
    );
    sql(&mut admin, "REVOKE SELECT ON VIEW d.v FROM reader");
    assert!(
        actor
            .execute("SELECT count(*) FROM d.v", &[], false)
            .is_err()
    );
    sql(&mut admin, "REVOKE SELECT ON TABLE d.t FROM reader");
    assert!(actor.execute(analyze, &[], false).is_err());
    assert!(
        actor
            .execute("SELECT count(*) FROM d.t", &[], false)
            .is_err()
    );
}

#[test]
fn group_names_are_case_insensitive_and_respect_parentheses() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE t (a BIGINT)");
    sql(&mut session, "INSERT INTO t VALUES (1), (1), (2)");
    assert_eq!(
        sql(
            &mut session,
            "SELECT A, count(*) FROM t GROUP BY (`a`) ORDER BY A"
        )
        .rows,
        vec![
            vec![Cell::Int(1), Cell::Int(2)],
            vec![Cell::Int(2), Cell::Int(1)]
        ]
    );
}

#[test]
fn compiled_filters_preserve_exact_and_three_valued_semantics() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE compiled_filter(\
         g BIGINT,amount DECIMAL(15,2),quantity DECIMAL(15,2),day DATE,label VARCHAR(4))",
    );
    sql(
        &mut session,
        "INSERT INTO compiled_filter VALUES\
         (1,0.02,23,'1994-06-01','a'),\
         (1,0.04,23,'1994-06-01','a'),\
         (1,0.01,23,'1994-06-01','x'),\
         (1,0.03,24,'1994-06-01','x'),\
         (1,0.03,23,'1993-12-31','x'),\
         (2,0.03,10,'1994-01-01','b'),\
         (2,NULL,20,'1994-06-01','x'),\
         (2,0.03,NULL,'1994-06-01','x'),\
         (2,0.03,20,NULL,'x')",
    );
    let predicate = "day >= DATE '1994-01-01' \
                     AND day < DATE '1994-01-01' + INTERVAL '1' YEAR \
                     AND amount BETWEEN 0.03 - 0.01 AND 0.03 + 0.01 \
                     AND quantity < 24";
    assert_eq!(
        sql(
            &mut session,
            &format!("SELECT SUM(quantity) FROM compiled_filter WHERE {predicate}"),
        )
        .rows,
        vec![vec![Cell::Decimal("56.00".into())]]
    );
    assert_eq!(
        sql(
            &mut session,
            &format!(
                "SELECT g,SUM(quantity) FROM compiled_filter WHERE {predicate} \
                 GROUP BY g ORDER BY g"
            ),
        )
        .rows,
        vec![
            vec![Cell::Int(1), Cell::Decimal("46.00".into())],
            vec![Cell::Int(2), Cell::Decimal("10.00".into())],
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            &format!(
                "SELECT g,GROUP_CONCAT(label) FROM compiled_filter WHERE {predicate} \
                 GROUP BY g ORDER BY g"
            ),
        )
        .rows,
        vec![
            vec![Cell::Int(1), Cell::Text("a,a".into())],
            vec![Cell::Int(2), Cell::Text("b".into())],
        ]
    );

    sql(&mut session, "CREATE TABLE wide_filter(v DECIMAL(65,0))");
    sql(
        &mut session,
        "INSERT INTO wide_filter VALUES\
         (10000000000000000000000000000000000000000),\
         (9999999999999999999999999999999999999999)",
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT SUM(v) FROM wide_filter \
             WHERE v >= CAST('10000000000000000000000000000000000000000' AS DECIMAL(65,0))",
        )
        .rows,
        vec![vec![Cell::Decimal(
            "10000000000000000000000000000000000000000".into()
        )]]
    );
}

#[test]
fn aggregation_rejects_state_budget_and_remains_usable() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE t (s TEXT)");
    // The keys exceed the resident budget, but the count fits in one cell.
    for i in 0..70 {
        sql(
            &mut session,
            &format!("INSERT INTO t VALUES ('{i}{}')", "x".repeat(62_000)),
        );
    }
    assert_eq!(
        sql(&mut session, "SELECT count(DISTINCT s) FROM t").rows,
        vec![vec![Cell::Int(70)]]
    );
    // A sibling aggregate still enforces its own non-spillable state limit.
    assert_eq!(
        session
            .execute(
                "SELECT count(DISTINCT s), GROUP_CONCAT(DISTINCT s) FROM t",
                &[],
                false,
            )
            .unwrap_err()
            .code,
        1037
    );
    assert_eq!(
        sql(&mut session, "SELECT count(*) FROM t").rows,
        vec![vec![Cell::Int(70)]]
    );
    use std::sync::atomic::Ordering;
    session.cancel.store(true, Ordering::Release);
    assert_eq!(
        session
            .execute("SELECT count(*) FROM t", &[], false)
            .unwrap_err()
            .code,
        1317
    );
    session.cancel.store(false, Ordering::Release);
    assert_eq!(
        sql(&mut session, "SELECT count(*) FROM t").rows,
        vec![vec![Cell::Int(70)]]
    );
}

#[test]
fn analyze_count_binds_and_runs_the_column_scan() {
    let fixture = Fixture::new_with_isolation(mors_kernel::engine::TransactionIsolation::Snapshot);
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE measures(a INT, b INT, v INT, k INT NOT NULL, PRIMARY KEY(a,b))",
    );
    let analyze = "EXPLAIN ANALYZE SELECT COUNT(*) FROM measures";
    let prepared = s.execute(analyze, &[], true).unwrap();
    assert!(prepared.rows.is_empty());
    assert_eq!(prepared.columns[0].name, "TP QUERY PLAN");
    assert_eq!(
        sql(&mut s, "SELECT count(a), count(v) FROM measures").rows,
        vec![vec![Cell::Int(0); 2]]
    );
    for (arg, expected) in [
        ("*", "starcount(1)"),
        ("a", "starcount(m.a)"),
        ("m.b", "starcount(m.b)"),
        ("k", "starcount(m.k)"),
        ("v", "count(m.v)"),
    ] {
        let reply = sql(
            &mut s,
            &format!("EXPLAIN ANALYZE SELECT COUNT({arg}) AS n FROM measures AS m"),
        );
        let lines = reply
            .rows
            .iter()
            .map(|r| match &r[0] {
                Cell::Text(t) => t.as_str(),
                _ => panic!(),
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            lines.contains("Table Scan on")
                && lines.contains(&format!("Aggregate Functions: {expected}")),
            "{lines}"
        );
        assert!(lines.contains("output rows=1") && lines.contains("time="));
    }
    sql(&mut s, "BEGIN");
    sql(&mut s, "INSERT INTO measures VALUES(1,1,NULL,3),(1,2,4,5)");
    assert_eq!(
        sql(
            &mut s,
            "SELECT count(*),count(a),count(b),count(v) FROM measures"
        )
        .rows,
        vec![vec![Cell::Int(2), Cell::Int(2), Cell::Int(2), Cell::Int(1)]]
    );
    sql(&mut s, analyze);
    let filtered = sql(&mut s, &format!("{analyze} WHERE a=1"));
    assert!(
        filtered
            .rows
            .iter()
            .any(|row| matches!(&row[0],Cell::Text(t) if t.contains("Filter Cond: a = 1")))
    );
    let faulty = "SELECT COUNT(*) FROM measures WHERE BIN('bad')='0'";
    let analysis = format!("EXPLAIN ANALYZE {faulty}");
    assert!(s.execute(&analysis, &[], true).unwrap().rows.is_empty());
    let expected = s.execute(faulty, &[], false).unwrap_err();
    let actual = s.execute(&analysis, &[], false).unwrap_err();
    assert_eq!(
        (actual.code, actual.message),
        (expected.code, expected.message)
    );
    sql(&mut s, "ROLLBACK");
    for invalid in [
        "count(x)",
        "count(DISTINCT a)",
        "count(a+1)",
        "sum(a)",
        "a",
        "count(*)+1",
    ] {
        for prepare in [true, false] {
            assert!(
                s.execute(
                    &format!("EXPLAIN ANALYZE SELECT {invalid} FROM measures"),
                    &[],
                    prepare
                )
                .is_err(),
                "{invalid}"
            );
        }
    }
    for suffix in [
        " WHERE missing=1",
        " GROUP BY v",
        " JOIN measures b ON measures.a=b.a",
        " LIMIT 0",
    ] {
        assert!(
            s.execute(&format!("{analyze}{suffix}"), &[], false)
                .is_err()
        );
    }
}

#[test]
fn bitwise_aggregates_use_unsigned_words_and_preserve_binary_widths() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE bits(g INT, a BIGINT, b BINARY(2), v VARBINARY(6))",
    );
    let query = "SELECT BIT_AND(a),BIT_OR(b),BIT_XOR(v) FROM bits";
    for prepare in [true, false] {
        let result = session.execute(query, &[], prepare).unwrap();
        assert_eq!(
            result
                .columns
                .iter()
                .map(|col| col.kind.as_str())
                .collect::<Vec<_>>(),
            ["uint64", "binary", "binary"]
        );
        assert_eq!(result.columns[1].length, Some(2));
        assert_eq!(result.columns[2].length, Some(6));
        if !prepare {
            assert_eq!(result.rows, vec![vec![Cell::Null; 3]]);
        }
    }
    sql(
        &mut session,
        "INSERT INTO bits VALUES(1,-1,x'ff33',x'ff33'),(2,NULL,NULL,NULL),(1,3,x'aa88',x'aa88'),(1,3,x'aa88',x'aa88')",
    );
    assert_eq!(
        sql(&mut session, query).rows,
        vec![vec![
            Cell::UInt(3),
            Cell::Binary(vec![255, 187]),
            Cell::Binary(vec![255, 51])
        ]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT g,bit_or(a),bit_xor(a),bit_and(v) FROM bits GROUP BY g ORDER BY g"
        )
        .rows,
        vec![
            vec![
                Cell::Int(1),
                Cell::UInt(u64::MAX),
                Cell::UInt(u64::MAX),
                Cell::Binary(vec![170, 0])
            ],
            vec![Cell::Int(2), Cell::Null, Cell::Null, Cell::Null]
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT bit_and(NULL),bit_or(-1),bit_xor(18446744073709551615)"
        )
        .rows,
        vec![vec![Cell::Null, Cell::UInt(u64::MAX), Cell::UInt(u64::MAX)]]
    );
    sql(&mut session, "INSERT INTO bits(v) VALUES(x'11')");
    let error = session.execute(query, &[], false).err().unwrap();
    assert_eq!(error.code, 20101);
    assert!(error.message.contains("equal length"));
}

#[test]
fn bitwise_aggregates_bind_before_scanning_and_reject_stored_views() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE bits(a INT,d DECIMAL(12,2),f FLOAT,t TIMESTAMP,b BLOB)",
    );
    for (arg, name) in [
        ("d", "DOUBLE"),
        ("f", "FLOAT"),
        ("t", "TIMESTAMP"),
        ("b", "BLOB"),
        ("a>2", "BOOL"),
        ("1.5", "DOUBLE"),
        ("x'ff'", "VARCHAR"),
    ] {
        let err = session
            .execute(&format!("SELECT BIT_OR({arg}) FROM bits"), &[], false)
            .err()
            .unwrap();
        assert_eq!(err.code, 20203, "{arg}");
        assert_eq!(
            err.message,
            format!("invalid argument aggregate function bit_or, bad value [{name}]")
        );
    }
    for query in [
        "SELECT BIT_AND(*) FROM bits",
        "SELECT BIT_XOR(a,a) FROM bits",
        "SELECT BIT_OR(sum(a)) FROM bits",
        "CREATE VIEW v AS SELECT BIT_AND(a) AS x FROM bits",
    ] {
        assert!(session.execute(query, &[], false).is_err(), "{query}");
    }
}

#[test]
fn bitwise_modifiers_context_and_group_filters_match_pinned_service() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE agg_bits(g INT, a INT UNSIGNED)");
    sql(
        &mut session,
        "INSERT INTO agg_bits VALUES(1, 4294967295),(1, 1),(2, NULL)",
    );
    assert_eq!(sql(&mut session,"SELECT g,bit_and(ALL a),bit_or(ALL a),bit_xor(a) AS x FROM agg_bits GROUP BY g HAVING x IS NOT NULL").rows,
        vec![vec![Cell::Int(1), Cell::UInt(1),Cell::UInt(4294967295),Cell::UInt(4294967294)]]);
    for (expr, code) in [
        ("bit_xor(ALL a)", 1064),
        ("bit_xor(DISTINCT a)", 1064),
        ("bit_or(DISTINCT a)", 20101),
        ("bit_and(DISTINCT a)", 20101),
        ("bit_or(sum(a))", 1149),
        ("sum(bit_and(a))", 1149),
    ] {
        assert_eq!(
            session
                .execute(&format!("SELECT {expr} FROM agg_bits"), &[], false)
                .err()
                .unwrap()
                .code,
            code,
            "{expr}"
        );
    }
    assert_eq!(
        session
            .execute("SELECT a FROM agg_bits WHERE bit_and(a)>1", &[], false)
            .err()
            .unwrap()
            .code,
        1149
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT bit_xor(BINARY 'abc'),bit_or(CAST('ab' AS BINARY(3)))"
        )
        .rows,
        vec![vec![
            Cell::Binary(b"abc".to_vec()),
            Cell::Binary(b"ab\0".to_vec())
        ]]
    );
}

#[test]
fn median_uses_middle_values_and_exact_decimal_scale() {
    for fixture in [
        Fixture::new(),
        Fixture::new_with_isolation(mors_kernel::engine::TransactionIsolation::Snapshot),
    ] {
        let mut s = fixture.session();
        sql(
            &mut s,
            "create table m(g int, n int, d decimal(34,10), u bigint unsigned)",
        );
        sql(
            &mut s,
            "insert into m values (1,5,-3.12,18446744073709551615),(1,1,-4.13,18446744073709551614),(1,null,null,null),(2,7,9007199254740993.1,7),(2,3,9007199254740993.2,2),(2,7,9007199254740993.3,1),(3,null,null,null)",
        );
        let query = "select g,median(n),median(distinct n),median(d),median(u) from m group by g order by g";
        let prepared = s.execute(query, &[], true).unwrap();
        let result = sql(&mut s, query);
        for cols in [&prepared.columns, &result.columns] {
            assert_eq!(cols[1].kind, "float");
            assert_eq!(
                (cols[3].kind.as_str(), cols[3].length, cols[3].scale),
                ("decimal", Some(38), Some(11))
            );
        }
        assert_eq!(
            result.rows,
            vec![
                vec![
                    Cell::Int(1),
                    Cell::Float(3.0),
                    Cell::Float(3.0),
                    Cell::Decimal("-3.62500000000".into()),
                    Cell::Float(u64::MAX as f64)
                ],
                vec![
                    Cell::Int(2),
                    Cell::Float(7.0),
                    Cell::Float(5.0),
                    Cell::Decimal("9007199254740993.20000000000".into()),
                    Cell::Float(2.0)
                ],
                vec![Cell::Int(3), Cell::Null, Cell::Null, Cell::Null, Cell::Null]
            ]
        );
        assert_eq!(
            sql(&mut s, "select median(n) from m where g=4").rows,
            vec![vec![Cell::Null]]
        );
        assert_eq!(
            sql(&mut s, "select g from m group by g having median(n)>5").rows,
            vec![vec![Cell::Int(2)]]
        );
    }
}

#[test]
fn median_binds_before_execution_and_checks_overflow() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    assert_eq!(
        sql(&mut s, "select median(null),median(-6372.2),median(all 4)").rows,
        vec![vec![
            Cell::Null,
            Cell::Decimal("-6372.20".into()),
            Cell::Float(4.0)
        ]]
    );
    sql(&mut s, "create table m(a float,b double,c varchar(9))");
    for (expr, code) in [
        ("median(c)", 20203),
        ("median(true)", 20203),
        ("median(1,2)", 1064),
        ("median(max(b))", 1149),
    ] {
        for prepare in [false, true] {
            assert_eq!(
                s.execute(&format!("select {expr} from m"), &[], prepare)
                    .unwrap_err()
                    .code,
                code
            );
        }
    }
    assert!(
        s.execute(
            "create view med as select median(b) as val from m",
            &[],
            false
        )
        .is_err()
    );
    sql(&mut s, "insert into m values (1.1,1.1,null),(2.2,2.2,null)");
    assert_eq!(
        sql(&mut s, "select median(a),median(b) from m").rows,
        vec![vec![
            Cell::Float(1.6500000357627869),
            Cell::Float(1.6500000000000001)
        ]]
    );
    assert!(
        s.execute(
            "select median(cast('99999999999999999999999999999999999999' as decimal(38,0)))",
            &[],
            false
        )
        .is_err()
    );
}

#[test]
fn single_argument_aggregate_reports_the_delimiter_after_the_complete_expression() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    for query in [
        "SELECT median(1,2,3);",
        "SELECT median(coalesce(null,1),2,3);",
    ] {
        let error = s.execute(query, &[], false).unwrap_err();
        assert_eq!(error.code, 1064);
        assert!(
            error.message.contains(&format!(
                "column {} near \",2,3);\"",
                query.find(",2,3").unwrap() + 1
            )),
            "{}",
            error.message
        );
    }
    assert_eq!(
        sql(&mut s, "select median(coalesce(null,1))").rows,
        vec![vec![Cell::Float(1.0)]]
    );
}

#[test]
fn vector_aggregate_rewrites_complete_scalar_expressions() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE scores(id INT, grade INT)");
    sql(
        &mut session,
        "INSERT INTO scores VALUES (1,5),(2,NULL),(3,5),(4,6)",
    );
    sql(&mut session, "CREATE VIEW report AS SELECT * FROM scores");
    for (text, want) in [
        (
            "SELECT SUBSTRING('abcdef' FROM MAX(((id))) FOR 2) AS a FROM report",
            vec![Cell::Text("de".into())],
        ),
        (
            "SELECT '4' LIKE CONCAT('%',MAX(id)) AS a FROM report",
            vec![Cell::Int(1)],
        ),
        (
            "SELECT TRIM(LEADING 'a' FROM MAX('abc')) AS a FROM report",
            vec![Cell::Text("bc".into())],
        ),
        (
            "SELECT '4' REGEXP CAST(MAX(id) AS CHAR) AS a FROM report",
            vec![Cell::Int(1)],
        ),
        (
            "SELECT DATE_ADD('2026-01-01',INTERVAL MAX(id) DAY) AS a FROM report",
            vec![Cell::Text("2026-01-05".into())],
        ),
        (
            "SELECT TIMESTAMPADD(DAY,MAX(id),DATE '2026-01-01') AS a FROM report",
            vec![Cell::Date("2026-01-05".into())],
        ),
        (
            "SELECT TIMESTAMPDIFF(DAY,DATE '2026-01-01',MAX(DATE '2026-01-05')) AS a FROM report",
            vec![Cell::Int(4)],
        ),
        (
            "SELECT (MAX(id),MIN(id)) IN (SELECT id,id-3 FROM scores) AS a FROM report",
            vec![Cell::Int(1)],
        ),
        (
            "SELECT (MAX(id),MIN(id)) IN (SELECT id,grade FROM scores) AS a FROM report",
            vec![Cell::Int(0)],
        ),
        (
            "SELECT CONCAT(MAX(id) IN (SELECT id FROM scores),'a') AS a FROM report",
            vec![Cell::Text("1a".into())],
        ),
        (
            "SELECT SUBSTRING('abcdef',MAX(id)) AS a FROM report WHERE id<0",
            vec![Cell::Null],
        ),
        (
            "SELECT SUBSTRING('abcdef',MAX(grade)) AS a FROM report WHERE grade IS NULL",
            vec![Cell::Null],
        ),
        (
            "SELECT TRIM(CAST(MAX(id) AS CHAR)) AS a FROM report HAVING MAX(id)=4 ORDER BY MAX(id)",
            vec![Cell::Text("4".into())],
        ),
    ] {
        let bound = session
            .execute(text, &[], true)
            .unwrap_or_else(|e| panic!("{text}: {e:?}"));
        let result = session
            .execute(text, &[], false)
            .unwrap_or_else(|e| panic!("{text}: {e:?}"));
        assert_eq!(result.rows, vec![want], "{text}");
        assert_eq!(bound.columns[0].name, "a", "{text}");
        assert_eq!(bound.columns[0].kind, result.columns[0].kind, "{text}");
    }
}

#[test]
fn vector_aggregate_uses_order_by_at_the_current_query_level() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE scores(id INT)");
    sql(&mut session, "INSERT INTO scores VALUES (1),(2),(3)");
    sql(&mut session, "CREATE VIEW report AS SELECT * FROM scores");
    for (text, want) in [
        ("SELECT 1 FROM report ORDER BY COUNT(*)", 1),
        ("SELECT 1 FROM report WHERE id<0 ORDER BY MAX(id)", 1),
        (
            "SELECT 1 FROM report ORDER BY (SELECT MAX(id) FROM scores)",
            3,
        ),
        ("SELECT MAX(id) OVER () FROM report ORDER BY id", 3),
        ("SELECT SUM(MAX(id)) OVER () FROM report", 1),
    ] {
        let result = session
            .execute(text, &[], false)
            .unwrap_or_else(|e| panic!("{text}: {e:?}"));
        assert_eq!(result.rows.len(), want, "{text}");
    }
}

#[test]
fn vector_aggregate_preserves_grouping_and_scalar_binding_errors() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE scores(id INT, grade INT)");
    sql(&mut session, "CREATE VIEW report AS SELECT * FROM scores");
    for (text, code, state, detail) in [
        (
            "SELECT grade, COUNT(*) FROM report",
            20302,
            "HY000",
            "report.grade",
        ),
        (
            "SELECT id FROM report GROUP BY id HAVING grade>1",
            20302,
            "HY000",
            "report.grade",
        ),
        (
            "SELECT id FROM report GROUP BY id ORDER BY grade",
            20302,
            "HY000",
            "report.grade",
        ),
        (
            "SELECT id FROM report WHERE SUM(bad)>0",
            1149,
            "HY000",
            "aggregate function sum",
        ),
        (
            "SELECT id FROM report WHERE BIT_OR(id)>0",
            1149,
            "HY000",
            "aggregate function bit_or",
        ),
        (
            "SELECT MAX(grade), (SELECT d.bad) FROM report d",
            20301,
            "HY000",
            "bad",
        ),
        (
            "SELECT COUNT(*),(SELECT bad) FROM report",
            20301,
            "HY000",
            "bad",
        ),
        ("SELECT orphan.* FROM report", 20301, "HY000", "orphan"),
        (
            "SELECT AVG(LOWER(id,id)) FROM report",
            20203,
            "HY000",
            "lower",
        ),
        (
            "SELECT id FROM report GROUP BY id HAVING IFNULL(COUNT(*))",
            20203,
            "HY000",
            "ifnull",
        ),
        (
            "SELECT COUNT(*) FROM report WHERE IFNULL(id)",
            20203,
            "HY000",
            "ifnull",
        ),
        (
            "SELECT COUNT(*) FROM report WHERE id IN (SELECT id FROM scores) AND LENGTH(id,grade)>1",
            20203,
            "HY000",
            "length",
        ),
        (
            "SELECT id IN (SELECT id FROM scores) AND LENGTH(id,grade)>1 FROM report",
            20203,
            "HY000",
            "length",
        ),
        (
            "SELECT CASE WHEN id IN (SELECT id FROM scores) THEN LENGTH(id,grade) ELSE 1 END FROM report",
            20203,
            "HY000",
            "length",
        ),
        (
            "SELECT CAST(id IN (SELECT id FROM scores) AS DECIMAL(2,3)) FROM report",
            1064,
            "42000",
            "DECIMAL precision",
        ),
        (
            "SELECT id IN (SELECT CAST(id AS DECIMAL(6,2)) FROM scores) FROM report",
            1235,
            "0A000",
            "IN subquery comparison between these types",
        ),
        (
            "SELECT r.id,(SELECT AVG(s.id)+r.id FROM (SELECT id FROM scores) s WHERE s.id=r.id) FROM report r",
            20302,
            "HY000",
            "r.id",
        ),
        (
            "SELECT COUNT(*),(SELECT MAX(s.id) FROM scores s WHERE s.id=r.id) FROM report r",
            20302,
            "HY000",
            "r.id",
        ),
        (
            "SELECT id FROM report ORDER BY LENGTH(id,grade)",
            20203,
            "HY000",
            "length",
        ),
        (
            "SELECT CAST(grade AS DECIMAL(2,3)) FROM report LIMIT 0",
            1064,
            "42000",
            "DECIMAL precision",
        ),
        (
            "SELECT id IN ((1,2)) FROM report",
            1064,
            "42000",
            "IN row values",
        ),
    ] {
        for prepare in [true, false] {
            let error = session.execute(text, &[], prepare).unwrap_err();
            assert_eq!(
                (error.code, error.state),
                (code, state),
                "{text}: {error:?}"
            );
            assert!(error.message.contains(detail), "{text}: {error:?}");
            assert!(!error.message.contains("__mors_"), "{text}: {error:?}");
        }
    }
}
