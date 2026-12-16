use crate::common::{Fixture, sql};
use mors_kernel::engine::Cell;

#[test]
fn nonrecursive_select_ctes_are_shared_by_joins_and_scalar_subqueries() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE supplier(s_suppkey INT PRIMARY KEY, s_name VARCHAR(20))",
    );
    sql(
        &mut session,
        "CREATE TABLE lineitem(l_suppkey INT, l_extendedprice DECIMAL(15,2), l_discount DECIMAL(15,2), l_shipdate DATE)",
    );
    sql(
        &mut session,
        "INSERT INTO supplier VALUES(1,'one'),(2,'two')",
    );
    sql(
        &mut session,
        "INSERT INTO lineitem VALUES(1,100.00,0.10,'1995-12-15'),(1,50.00,0.00,'1995-12-16'),(2,80.00,0.00,'1995-12-15'),(2,999.00,0.00,'1994-01-01')",
    );
    let reply = sql(
        &mut session,
        "WITH revenue0 AS (SELECT l_suppkey AS supplier_no,sum(l_extendedprice*(1-l_discount)) AS total_revenue FROM lineitem WHERE l_shipdate>=DATE '1995-12-01' AND l_shipdate<DATE '1995-12-01'+INTERVAL '3' MONTH GROUP BY l_suppkey) SELECT s_suppkey,s_name,total_revenue FROM supplier,revenue0 WHERE s_suppkey=supplier_no AND total_revenue=(SELECT max(total_revenue) FROM revenue0) ORDER BY s_suppkey",
    );
    assert_eq!(
        reply.rows,
        vec![vec![
            Cell::Int(1),
            Cell::Text("one".into()),
            Cell::Decimal("140.0000".into()),
        ]]
    );
}

#[test]
fn direct_recursive_cte_locking_read_reports_the_matrixone_diagnostic() {
    let f = Fixture::new();
    let mut s = f.session();
    sql(&mut s, "CREATE TABLE tree(id INT PRIMARY KEY,parent INT)");
    sql(&mut s, "INSERT INTO tree VALUES (1,0),(2,1),(3,2)");
    let cte = "WITH RECURSIVE walk AS (SELECT id,parent FROM tree WHERE id=1 UNION ALL SELECT t.id,t.parent FROM tree t JOIN walk ON t.parent=walk.id)";
    for prepare in [false, true] {
        let error = s
            .execute(
                &format!("{cte} SELECT * FROM walk FOR UPDATE"),
                &[],
                prepare,
            )
            .unwrap_err();
        assert_eq!(
            (error.code, error.state, error.message.as_str()),
            (
                20105,
                "HY000",
                "not supported: SELECT ... FOR UPDATE on a recursive CTE"
            )
        );
    }
    for query in [
        format!("{cte} SELECT * FROM walk"),
        format!("{cte} SELECT id FROM tree FOR UPDATE"),
        "WITH RECURSIVE walk AS (SELECT id FROM tree) SELECT * FROM walk FOR UPDATE".into(),
        "WITH RECURSIVE walk AS (SELECT id FROM tree UNION ALL SELECT id FROM default.walk) SELECT * FROM walk FOR UPDATE".into(),
        "WITH RECURSIVE walk AS (SELECT id FROM tree UNION ALL SELECT t.id FROM tree t LEFT JOIN walk ON t.id=walk.id) SELECT * FROM walk FOR UPDATE".into(),
        "WITH RECURSIVE walk AS (SELECT id FROM walk UNION ALL SELECT id FROM walk) SELECT * FROM walk FOR UPDATE".into(),
    ] {
        let error = s.execute(&query, &[], false).unwrap_err();
        assert_eq!((error.code, error.state), (1235, "0A000"), "{query}");
    }
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM tree").rows,
        vec![vec![Cell::Int(3)]]
    );
}

#[test]
fn ordinary_cte_preparation_and_execution_keep_parameters() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE cte_source(id INT)");
    sql(&mut session, "INSERT INTO cte_source VALUES (1),(2),(3)");
    let query = "WITH c AS (SELECT id FROM cte_source WHERE id > ?) SELECT id FROM c ORDER BY id";
    assert_eq!(session.execute(query, &[], true).unwrap().parameters, 1);
    assert_eq!(
        session.execute(query, &[Cell::Int(1)], false).unwrap().rows,
        vec![vec![Cell::Int(2)], vec![Cell::Int(3)]]
    );
}

#[test]
fn cte_parameter_expansion_rejects_lost_duplicated_or_reordered_values() {
    let fixture = Fixture::new();
    let mut session = fixture.engine.as_ref().unwrap().session();
    for query in [
        "WITH c AS (SELECT ? AS n) SELECT 1",
        "WITH c AS (SELECT ? AS n) SELECT a.n FROM c a, c b",
        "WITH a AS (SELECT ? AS n), b AS (SELECT ? AS n) SELECT b.n,a.n FROM b,a",
    ] {
        assert!(session.execute(query, &[], true).is_err(), "{query}");
    }
    let query = "WITH c AS (SELECT ? AS n) SELECT n FROM c";
    session.execute(query, &[], true).unwrap();
    assert_eq!(
        session.execute(query, &[Cell::Int(9)], false).unwrap().rows,
        vec![vec![Cell::Int(9)]]
    );
}

#[test]
fn cte_declarations_bind_and_reauthorize_even_when_unreferenced() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE DATABASE cte_auth",
        "CREATE TABLE cte_auth.secret(id INT)",
        "CREATE TABLE default.secret(id INT)",
        "INSERT INTO cte_auth.secret VALUES (7)",
        "CREATE TABLE cte_auth.dst(id INT)",
        "INSERT INTO cte_auth.dst VALUES (1)",
        "CREATE ROLE cte_reader",
        "CREATE ROLE cte_consumer",
        "CREATE USER cte_user IDENTIFIED BY 'synthetic' DEFAULT ROLE cte_reader",
        "CREATE USER cte_other IDENTIFIED BY 'synthetic' DEFAULT ROLE cte_consumer",
        "GRANT CREATE VIEW ON DATABASE cte_auth TO cte_reader",
        "GRANT UPDATE ON TABLE cte_auth.dst TO cte_reader",
        "GRANT SELECT ON TABLE cte_auth.dst TO cte_reader",
    ] {
        sql(&mut admin, statement);
    }
    let identity = engine
        .internal_account_user("sys", "cte_user", None)
        .unwrap()
        .unwrap();
    let mut reader = engine.session_for_user(identity.session).unwrap();
    let identity = engine
        .internal_account_user("sys", "cte_other", None)
        .unwrap()
        .unwrap();
    let mut consumer = engine.session_for_user(identity.session).unwrap();
    let unused = "WITH x AS (SELECT id FROM cte_auth.secret) SELECT 1";
    let used = "WITH x AS (SELECT id FROM cte_auth.secret) SELECT id FROM x";
    let chain = "WITH x AS (SELECT id FROM cte_auth.secret), y AS (SELECT id FROM x) SELECT 1";
    let nested = "WITH x AS (SELECT (SELECT id FROM cte_auth.secret) AS n) SELECT 1";
    let update = "WITH x AS (SELECT id FROM cte_auth.secret) UPDATE cte_auth.dst SET id=2";
    // A preceding CTE shadows the table with the same name. A later CTE is
    // not visible early, so its missing relation must still fail binding.
    assert_eq!(
        sql(
            &mut reader,
            "WITH secret AS (SELECT 1 AS id), y AS (SELECT id FROM secret) SELECT id FROM y"
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
    assert!(
        reader
            .execute(
                "WITH x AS (SELECT id FROM later), later AS (SELECT 1 AS id) SELECT 1",
                &[],
                false
            )
            .is_err()
    );
    for query in [unused, used, chain, nested, update] {
        for prepare in [false, true] {
            assert!(reader.execute(query, &[], prepare).is_err(), "{query}");
        }
    }
    assert!(
        reader
            .execute(&format!("PREPARE p FROM '{unused}'"), &[], false)
            .is_err()
    );
    let create =
        "CREATE VIEW cte_auth.v AS WITH x AS (SELECT id FROM cte_auth.secret) SELECT 1 AS value";
    assert!(reader.execute(create, &[], false).is_err());
    sql(
        &mut admin,
        "GRANT SELECT ON TABLE cte_auth.secret TO cte_reader",
    );
    for query in [unused, used, chain, nested] {
        reader.execute(query, &[], true).unwrap();
        assert_eq!(sql(&mut reader, query).rows.len(), 1);
    }
    sql(&mut reader, update);
    assert_eq!(
        sql(&mut admin, "SELECT id FROM cte_auth.dst").rows,
        vec![vec![Cell::Int(2)]]
    );
    sql(&mut reader, &format!("PREPARE p FROM '{unused}'"));
    sql(&mut reader, create);
    sql(&mut admin, "GRANT SELECT ON VIEW cte_auth.v TO cte_reader");
    sql(
        &mut admin,
        "GRANT SELECT ON VIEW cte_auth.v TO cte_consumer",
    );
    assert_eq!(
        sql(&mut reader, "SELECT * FROM cte_auth.v").rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(&mut consumer, "SELECT * FROM cte_auth.v").rows,
        vec![vec![Cell::Int(1)]]
    );
    sql(&mut reader, "SET view_security_type = 'INVOKER'");
    sql(
        &mut reader,
        "CREATE VIEW cte_auth.vi AS WITH x AS (SELECT id FROM cte_auth.secret) SELECT 1 AS value",
    );
    sql(
        &mut admin,
        "GRANT SELECT ON VIEW cte_auth.vi TO cte_consumer",
    );
    assert!(
        consumer
            .execute("SELECT * FROM cte_auth.vi", &[], false)
            .is_err()
    );
    sql(
        &mut admin,
        "GRANT SELECT ON TABLE cte_auth.secret TO cte_consumer",
    );
    assert_eq!(
        sql(&mut consumer, "SELECT * FROM cte_auth.vi").rows,
        vec![vec![Cell::Int(1)]]
    );
    sql(
        &mut admin,
        "REVOKE SELECT ON TABLE cte_auth.secret FROM cte_consumer",
    );
    assert!(
        consumer
            .execute("SELECT * FROM cte_auth.vi", &[], false)
            .is_err()
    );
    for query in [
        "WITH x AS (SELECT id FROM cte_auth.missing) SELECT 1",
        "WITH x AS (SELECT missing FROM cte_auth.secret) SELECT 1",
        "WITH x AS (SELECT SUM(true) AS v FROM cte_auth.secret) SELECT 1",
        "WITH RECURSIVE x AS (SELECT id FROM cte_auth.secret) SELECT 1",
        "WITH x AS (SELECT id FROM cte_auth.secret), x AS (SELECT 1) SELECT 1",
        "WITH x AS (SELECT 1) SELECT * FROM (WITH x AS (SELECT id FROM cte_auth.secret) SELECT * FROM x) q",
    ] {
        assert!(reader.execute(query, &[], false).is_err(), "{query}");
        assert!(reader.execute(query, &[], true).is_err(), "{query}");
    }
    sql(
        &mut admin,
        "REVOKE SELECT ON TABLE cte_auth.secret FROM cte_reader",
    );
    for query in [
        unused,
        used,
        chain,
        nested,
        update,
        "EXECUTE p",
        "SELECT * FROM cte_auth.v",
    ] {
        assert!(reader.execute(query, &[], false).is_err(), "{query}");
    }
    assert!(
        consumer
            .execute("SELECT * FROM cte_auth.v", &[], false)
            .is_err()
    );

    sql(&mut admin, "BEGIN");
    sql(&mut admin, "CREATE TABLE cte_auth.tx_only (id INT)");
    let transaction_query = "WITH c AS (SELECT id FROM cte_auth.tx_only) SELECT 1";
    assert_eq!(
        sql(&mut admin, transaction_query).rows,
        vec![vec![Cell::Int(1)]]
    );
    sql(&mut admin, "ROLLBACK");
    assert!(admin.execute(transaction_query, &[], false).is_err());
}

#[test]
fn cte_declaration_authorization_is_scoped_to_the_tenant() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut system = engine.session();
    for account in ["cte_a", "cte_b"] {
        sql(
            &mut system,
            &format!("CREATE ACCOUNT {account} ADMIN_NAME admin IDENTIFIED BY 'synthetic'"),
        );
    }
    let session = |account: &str| {
        let tenant = engine
            .internal_account_admin(account, "admin")
            .unwrap()
            .unwrap()
            .tenant;
        engine.session_for_tenant(tenant).unwrap()
    };
    let mut a = session("cte_a");
    let mut b = session("cte_b");
    for admin in [&mut a, &mut b] {
        for statement in [
            "CREATE TABLE default.t(id INT)",
            "CREATE ROLE reader",
            "CREATE USER reader_user IDENTIFIED BY 'synthetic' DEFAULT ROLE reader",
        ] {
            sql(admin, statement);
        }
    }
    sql(&mut a, "GRANT SELECT ON TABLE default.t TO reader");
    let reader = |account: &str| {
        let identity = engine
            .internal_account_user(account, "reader_user", None)
            .unwrap()
            .unwrap();
        engine.session_for_user(identity.session).unwrap()
    };
    let mut reader_a = reader("cte_a");
    let mut reader_b = reader("cte_b");
    for op in ["EXCEPT", "INTERSECT ALL"] {
        let q = format!("SELECT 0 {op} SELECT id FROM default.t");
        assert!(reader_b.execute(&q, &[], false).is_err());
        assert!(reader_a.execute(&q, &[], false).is_ok());
    }
    let branch = "SELECT 0 UNION ALL (WITH c AS (SELECT id FROM default.t) SELECT 1)";
    assert!(reader_b.execute(branch, &[], false).is_err());
    assert_eq!(sql(&mut reader_a, branch).rows.len(), 2);
    let query = "WITH c AS (SELECT id FROM default.t) SELECT 1";
    assert_eq!(sql(&mut reader_a, query).rows, vec![vec![Cell::Int(1)]]);
    assert!(reader_b.execute(query, &[], false).is_err());
    sql(&mut b, "GRANT SELECT ON TABLE default.t TO reader");
    assert_eq!(sql(&mut reader_b, query).rows, vec![vec![Cell::Int(1)]]);
    sql(&mut a, "REVOKE SELECT ON TABLE default.t FROM reader");
    assert!(reader_a.execute(query, &[], false).is_err());
    assert_eq!(sql(&mut reader_b, query).rows, vec![vec![Cell::Int(1)]]);
}

#[test]
fn parenthesized_query_clauses_and_independent_union_scopes() {
    let f = Fixture::new();
    let mut s = f.session();
    sql(&mut s, "CREATE TABLE nums(a INT, b INT)");
    sql(&mut s, "INSERT INTO nums VALUES(7,1),(5,3),(6,2)");
    assert_eq!(
        sql(
            &mut s,
            "(((SELECT a FROM nums) ORDER BY b DESC)) LIMIT 2 OFFSET 1"
        )
        .rows,
        vec![vec![Cell::Int(6)], vec![Cell::Int(7)]]
    );
    assert_eq!(
        sql(
            &mut s,
            "(SELECT a FROM nums UNION SELECT b FROM nums) ORDER BY a LIMIT 2"
        )
        .rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );
    let error = s
        .execute(
            "(SELECT a FROM nums UNION SELECT b FROM nums) ORDER BY b",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!(
        (error.code, error.state, error.message.as_str()),
        (20301, "HY000", "invalid input: column b does not exist")
    );
    for clause in ["ORDER BY a", "LIMIT 1"] {
        let err = s
            .execute(
                &format!("(((SELECT a FROM nums {clause}))) {clause}"),
                &[],
                false,
            )
            .unwrap_err();
        assert_eq!((err.code, err.state), (1149, "HY000"));
        assert!(err.message.contains("multiple"));
    }
    let q = "(WITH part AS (SELECT a FROM nums WHERE b=?) SELECT * FROM part) UNION ALL (WITH part AS (SELECT b FROM nums WHERE a=?) SELECT * FROM part)";
    assert_eq!(s.execute(q, &[], true).unwrap().parameters, 2);
    assert_eq!(
        s.execute(q, &[Cell::Int(3), Cell::Int(7)], false)
            .unwrap()
            .rows,
        vec![vec![Cell::Int(5)], vec![Cell::Int(1)]]
    );
    for bad in [
        "(WITH p AS (SELECT * FROM missing) SELECT 1) UNION ALL SELECT 2",
        "(WITH p AS (SELECT 1) SELECT * FROM p) UNION ALL SELECT * FROM p",
        "(WITH p AS (SELECT ? AS a) SELECT a FROM p UNION ALL SELECT a FROM p) UNION SELECT 1",
        "(SELECT 1 FOR UPDATE) LIMIT 1",
        "(SELECT a FROM nums LIMIT ?) ORDER BY b+?",
        "(WITH p AS (SELECT ? AS a) SELECT a FROM p,p p2) UNION SELECT 1",
    ] {
        assert!(s.execute(bad, &[], true).is_err(), "{bad}");
    }
}

#[test]
fn set_operations_use_aligned_keys_nulls_and_multiplicities() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    for q in [
        "CREATE TABLE lhs (x INT, y VARCHAR(8))",
        "CREATE TABLE rhs (x BIGINT, y VARCHAR(12))",
        "INSERT INTO lhs VALUES (1,'a'),(1,'a'),(1,'a'),(2,NULL),(2,NULL),(NULL,'b'),(NULL,'b'),(3,'b')",
        "INSERT INTO rhs VALUES (1,'a'),(1,'a'),(1,'b'),(NULL,'b'),(3,NULL)",
    ] {
        sql(&mut s, q);
    }
    let one = vec![Cell::Int(1), Cell::Text("a".into())];
    let null = vec![Cell::Null, Cell::Text("b".into())];
    assert_eq!(
        sql(
            &mut s,
            "(SELECT x FROM lhs) MINUS (SELECT x FROM rhs) ORDER BY x"
        )
        .rows,
        vec![vec![Cell::Int(2)]]
    );
    for op in ["EXCEPT", "MINUS DISTINCT"] {
        let q = format!("SELECT x,y FROM lhs {op} SELECT x,y FROM rhs ORDER BY x");
        assert_eq!(
            sql(&mut s, &q).rows,
            vec![
                vec![Cell::Int(2), Cell::Null],
                vec![Cell::Int(3), Cell::Text("b".into())]
            ]
        );
    }
    assert_eq!(
        sql(
            &mut s,
            "SELECT x,y FROM lhs INTERSECT SELECT x,y FROM rhs ORDER BY x NULLS LAST"
        )
        .rows,
        vec![one.clone(), null.clone()]
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT x,y FROM lhs INTERSECT ALL SELECT x,y FROM rhs ORDER BY x NULLS LAST"
        )
        .rows,
        vec![one.clone(), one, null]
    );
    assert_eq!(
        sql(&mut s, "SELECT 1 UNION SELECT 2 INTERSECT SELECT 3").rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(&mut s, "SELECT 1 INTERSECT SELECT '1'").rows,
        vec![vec![Cell::Text("1".into())]]
    );
    assert_eq!(
        sql(&mut s, "SELECT 1 AS `minus` EXCEPT SELECT 2").columns[0].name,
        "minus"
    );
    let prepared = "(WITH c AS (SELECT x FROM lhs WHERE x>?) SELECT x FROM c) EXCEPT SELECT x FROM rhs ORDER BY x LIMIT ?";
    assert!(s.execute(prepared, &[], true).is_ok());
    assert_eq!(
        s.execute(prepared, &[Cell::Int(0), Cell::Int(1)], false)
            .unwrap()
            .rows,
        vec![vec![Cell::Int(2)]]
    );
    for q in [
        "SELECT 1 INTERSECT SELECT 1,2",
        "SELECT 1 EXCEPT SELECT * FROM missing",
    ] {
        assert!(s.execute(q, &[], false).is_err(), "{q}");
    }
}

#[test]
fn calendar_and_approximate_sets_cast_before_key_comparison() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    for q in [
        "SET time_zone='+08:00'",
        "CREATE TABLE calendar_values(d DATE, dt DATETIME(6), ts TIMESTAMP(6), f FLOAT, n DECIMAL(8,2))",
        "INSERT INTO calendar_values VALUES ('2024-02-29','2024-02-29 00:00:00.999999','2024-02-29 00:00:00.999999',1.1,1.1),(NULL,NULL,NULL,2,2)",
    ] {
        sql(&mut s, q);
    }
    assert!(
        sql(
            &mut s,
            "SELECT d FROM calendar_values MINUS (SELECT dt FROM calendar_values)"
        )
        .rows
        .is_empty()
    );
    assert!(
        sql(
            &mut s,
            "SELECT ts FROM calendar_values EXCEPT SELECT dt FROM calendar_values"
        )
        .rows
        .is_empty()
    );
    assert_eq!(sql(&mut s,"SELECT d FROM calendar_values WHERE d IS NOT NULL UNION ALL SELECT ts FROM calendar_values LIMIT 1").rows,vec![vec![Cell::Timestamp("2024-02-29 00:00:00.000000".into())]]);
    sql(&mut s, "SET time_zone='UTC'");
    assert_eq!(
        sql(
            &mut s,
            "SELECT ts FROM calendar_values EXCEPT SELECT dt FROM calendar_values"
        )
        .rows,
        vec![vec![Cell::DateTime("2024-02-28 16:00:00.000000".into())]]
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT n FROM calendar_values EXCEPT SELECT f FROM calendar_values"
        )
        .rows,
        vec![vec![Cell::Float(1.1)]]
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT f FROM calendar_values EXCEPT SELECT n FROM calendar_values"
        )
        .rows,
        vec![vec![Cell::Float(f64::from(1.1f32))]]
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT n FROM calendar_values INTERSECT SELECT f FROM calendar_values"
        )
        .rows,
        vec![vec![Cell::Float(2.0)]]
    );
}

#[test]
fn duplicate_set_headings_preserve_positions_for_distinct_and_ordering() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    let text = |v: &str| Cell::Text(v.into());
    let r = sql(
        &mut s,
        "SELECT 2 AS x,'a' AS x UNION SELECT 2,'b' UNION SELECT 1,'c' ORDER BY 2 DESC",
    );
    assert_eq!(
        r.rows,
        vec![
            vec![Cell::Int(1), text("c")],
            vec![Cell::Int(2), text("b")],
            vec![Cell::Int(2), text("a")]
        ]
    );
    assert_eq!(r.columns[0].name, r.columns[1].name);
    sql(&mut s, "CREATE TABLE pairs(n INT, group_id INT)");
    sql(&mut s, "INSERT INTO pairs VALUES (5,1),(5,2),(6,1),(9,2)");
    let left = "SELECT a.n,b.n FROM pairs a LEFT JOIN pairs b ON a.n=b.n AND b.group_id=2 WHERE a.group_id=1";
    let right = "SELECT a.n,b.n FROM pairs b LEFT JOIN pairs a ON a.n=b.n AND a.group_id=1 WHERE b.group_id=2";
    for (query, row) in [
        (
            format!("{left} EXCEPT {right}"),
            vec![Cell::Int(6), Cell::Null],
        ),
        (
            format!("{right} MINUS {left}"),
            vec![Cell::Null, Cell::Int(9)],
        ),
        (
            format!("{right} INTERSECT {left}"),
            vec![Cell::Int(5), Cell::Int(5)],
        ),
    ] {
        assert_eq!(sql(&mut s, &query).rows, vec![row]);
    }
}

#[test]
fn set_alignment_converts_numeric_keys_before_boolean_distinct() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE TABLE flags(n TINYINT, b BOOL)");
    sql(
        &mut s,
        "INSERT INTO flags VALUES (-4,true),(2,false),(0,true),(NULL,NULL)",
    );
    for q in [
        "SELECT n AS v FROM flags UNION SELECT b FROM flags ORDER BY v NULLS LAST",
        "SELECT b AS v FROM flags UNION SELECT n FROM flags ORDER BY v NULLS LAST",
    ] {
        assert_eq!(
            sql(&mut s, q).rows,
            vec![vec![Cell::Int(0)], vec![Cell::Int(1)], vec![Cell::Null]]
        );
    }
}

#[test]
fn set_alignment_keeps_decimal_literal_digits_across_nested_branches() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    let query = "SELECT a FROM (SELECT 1.00000000000000001 AS a UNION SELECT 1.00000000000000002 UNION SELECT -2.75) d ORDER BY a";
    assert!(s.execute(query, &[], true).is_ok());
    assert_eq!(
        sql(&mut s, query).rows,
        vec![
            vec![Cell::Decimal("-2.75000000000000000".into())],
            vec![Cell::Decimal("1.00000000000000001".into())],
            vec![Cell::Decimal("1.00000000000000002".into())]
        ]
    );
    let error = s
        .execute(
            "SELECT CAST(a AS DECIMAL(3,2)) FROM (SELECT 12.3456 AS a UNION SELECT 1.20) d",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!(
        (error.code, error.message.as_str()),
        (
            20301,
            "invalid input: 12.3456 beyond the range, can't be converted to Decimal64(3,2)."
        )
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT 1.25 UNION ALL SELECT 4e0 UNION ALL SELECT 2.5"
        )
        .rows,
        vec![
            vec![Cell::Float(1.25)],
            vec![Cell::Float(4.)],
            vec![Cell::Float(2.5)]
        ]
    );
}

#[test]
fn set_alignment_unary_minus_binds_character_operands_as_signed_integers() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    assert_eq!(
        sql(&mut s, "SELECT -' 234 ', -CONCAT('3','71'), -NULL").rows,
        vec![vec![Cell::Int(-234), Cell::Int(-371), Cell::Null]]
    );
    for (q, code) in [
        ("SELECT -'3x'", 20203),
        ("SELECT -'3.14'", 20203),
        ("SELECT -'9223372036854775808'", 1690),
    ] {
        assert_eq!(s.execute(q, &[], false).unwrap_err().code, code);
    }
}

#[test]
fn set_quantifiers_preserve_null_and_non_null_multiplicity() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE set_left (val INT)",
        "CREATE TABLE set_right (val INT)",
        "INSERT INTO set_left VALUES (1),(1),(1),(2),(NULL),(NULL)",
        "INSERT INTO set_right VALUES (1),(1),(3),(NULL)",
    ] {
        sql(&mut session, statement);
    }
    use Cell::{Int, Null};
    for (operator, expected) in [
        ("INTERSECT ALL", vec![Int(1), Int(1), Null]),
        (
            "UNION ALL",
            vec![
                Int(1),
                Int(1),
                Int(1),
                Int(1),
                Int(1),
                Int(2),
                Int(3),
                Null,
                Null,
                Null,
            ],
        ),
        ("UNION", vec![Int(1), Int(2), Int(3), Null]),
        ("INTERSECT", vec![Int(1), Null]),
        ("EXCEPT", vec![Int(2)]),
        ("MINUS", vec![Int(2)]),
    ] {
        let result = sql(
            &mut session,
            &format!(
                "SELECT val AS left_val FROM set_left {operator} SELECT val AS right_val FROM set_right ORDER BY left_val NULLS LAST"
            ),
        );
        assert_eq!(result.columns[0].name, "left_val");
        assert_eq!(
            result.rows,
            expected
                .into_iter()
                .map(|value| vec![value])
                .collect::<Vec<_>>(),
            "{operator}"
        );
    }
    assert!(
        sql(
            &mut session,
            "(SELECT val FROM set_left LIMIT 0) INTERSECT ALL SELECT val FROM set_right"
        )
        .rows
        .is_empty()
    );
}

#[test]
fn except_and_minus_reject_all_in_nested_and_prepared_queries() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    for operator in ["EXCEPT ALL", "MINUS ALL"] {
        for pair in [("1", "1"), ("1", "2")] {
            let set = format!("SELECT {} {operator} SELECT {}", pair.0, pair.1);
            for q in [
                set.clone(),
                format!("SELECT * FROM ({set}) d"),
                format!("WITH c AS ({set}) SELECT 1"),
            ] {
                for prepare in [false, true] {
                    let error = s.execute(&q, &[], prepare).unwrap_err();
                    assert_eq!(
                        (error.code, error.state, error.message.as_str()),
                        (1235, "0A000", "EXCEPT/MINUS ALL clause"),
                        "{q}"
                    );
                }
            }
            let error = s
                .execute(&format!("PREPARE p FROM '{set}'"), &[], false)
                .unwrap_err();
            assert_eq!(
                (error.code, error.state, error.message.as_str()),
                (1235, "0A000", "EXCEPT/MINUS ALL clause")
            );
        }
    }
    for q in [
        "SELECT 1 EXCEPT SELECT 2",
        "SELECT 1 MINUS SELECT 2",
        "SELECT 1 INTERSECT ALL SELECT 1",
    ] {
        assert_eq!(sql(&mut s, q).rows, vec![vec![Cell::Int(1)]], "{q}");
    }
}

#[test]
fn set_branches_preserve_no_from_and_order_position_diagnostics() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    for (q, code, state, detail) in [
        (
            "SELECT bad UNION ALL SELECT 1",
            20301,
            "HY000",
            "column bad does not exist",
        ),
        (
            "(SELECT 1 AS n ORDER BY 99) UNION ALL SELECT 2",
            1149,
            "42000",
            "ORDER BY position 99 is not in select list",
        ),
        (
            "SELECT 1 AS n UNION ALL SELECT 2 ORDER BY 99",
            1149,
            "42000",
            "ORDER BY position 99 is not in select list",
        ),
    ] {
        for prepare in [false, true] {
            let error = s.execute(q, &[], prepare).unwrap_err();
            assert_eq!((error.code, error.state), (code, state), "{q}: {error:?}");
            assert!(error.message.contains(detail), "{q}: {error:?}");
            assert!(!error.message.contains("__mors_"), "{q}: {error:?}");
        }
    }
    let q = "(SELECT 2 AS n ORDER BY 1) UNION ALL SELECT 1 ORDER BY 1";
    assert!(s.execute(q, &[], true).unwrap().rows.is_empty());
    let reply = sql(&mut s, q);
    assert_eq!(reply.columns[0].name, "n");
    assert_eq!(reply.rows, vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]);
}
