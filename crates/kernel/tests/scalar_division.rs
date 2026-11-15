mod common;

use common::{Fixture, sql};
use mors_kernel::engine::Cell;

#[test]
fn division_and_remainder_preserve_precedence_nulls_and_bounds() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    let result = sql(
        &mut session,
        "SELECT 7/2, -7 DIV 2, 7 DIV -2, -7%2, 7%-2, 10 DIV 0, 10%0, 10/0, NULL DIV 0, MOD(-7,2), 7 MOD 2",
    );
    assert_eq!(
        result.rows,
        vec![vec![
            Cell::Float(3.5),
            Cell::Int(-3),
            Cell::Int(-3),
            Cell::Int(-1),
            Cell::Int(1),
            Cell::Null,
            Cell::Null,
            Cell::Null,
            Cell::Null,
            Cell::Int(-1),
            Cell::Int(1)
        ]]
    );
    let result = sql(
        &mut session,
        "SELECT 20 DIV 3 * 2, 20 DIV 3 DIV 2, 20 MOD 6 + 1, 1 + 20 DIV 3, 20 / 4 * 2",
    );
    assert_eq!(
        result.rows,
        vec![vec![
            Cell::Int(12),
            Cell::Int(3),
            Cell::Int(3),
            Cell::Int(7),
            Cell::Float(10.0)
        ]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT CAST('-9223372036854775808' AS SIGNED) % -1"
        )
        .rows,
        vec![vec![Cell::Int(0)]]
    );
    assert_eq!(
        session
            .execute(
                "SELECT CAST('-9223372036854775808' AS SIGNED) DIV -1",
                &[],
                false
            )
            .unwrap_err()
            .code,
        1690
    );
    let text = sql(&mut session, "SELECT '1' DIV 2, '1'/2");
    assert_eq!(text.rows, vec![vec![Cell::Int(0), Cell::Float(0.5)]]);
    assert_eq!(text.columns[0].kind, "int");
    assert_eq!(text.columns[1].kind, "float");
    for invalid in [
        "SELECT 1 DIV",
        "SELECT 1 MOD",
        "SELECT 1 DIV )",
        "SELECT MOD(1)",
        "SELECT true / 2",
    ] {
        assert!(session.execute(invalid, &[], false).is_err(), "{invalid}");
    }
    let decimal = sql(
        &mut session,
        "SELECT 1.5%1,(0.1+0.2)%(0.1+0.1),(0.1+0.2)/(0.1+0.1),1.0/256.0,-1.0/256.0,7.5 DIV 2,-7.5 DIV 2,7.5 DIV -2,-7.5%2,7.5%-2",
    );
    assert_eq!(
        decimal.rows,
        vec![vec![
            Cell::Decimal("0.5".into()),
            Cell::Decimal("0.1".into()),
            Cell::Decimal("1.5000000".into()),
            Cell::Decimal("0.0039063".into()),
            Cell::Decimal("-0.0039063".into()),
            Cell::Int(3),
            Cell::Int(-3),
            Cell::Int(-3),
            Cell::Decimal("-1.5".into()),
            Cell::Decimal("1.5".into()),
        ]]
    );
    assert_eq!(
        decimal
            .columns
            .iter()
            .map(|column| (column.kind.as_str(), column.scale))
            .collect::<Vec<_>>(),
        vec![
            ("decimal", Some(1)),
            ("decimal", Some(1)),
            ("decimal", Some(7)),
            ("decimal", Some(7)),
            ("decimal", Some(7)),
            ("int", None),
            ("int", None),
            ("int", None),
            ("decimal", Some(1)),
            ("decimal", Some(1)),
        ]
    );
    let modulo = sql(
        &mut session,
        "SELECT CAST(10.5 AS DECIMAL(10,2)) % CAST(0 AS DECIMAL(10,2)), CAST(10.5 AS DECIMAL(10,2)) % CAST(2 AS DECIMAL(10,2)), CAST(10.5 AS DECIMAL(10,2)) % NULL, NULL % CAST(10.5 AS DECIMAL(10,2))",
    );
    assert_eq!(
        modulo.rows,
        vec![vec![
            Cell::Null,
            Cell::Decimal("0.50".into()),
            Cell::Null,
            Cell::Null
        ]]
    );
    for column in &modulo.columns {
        assert_eq!(column.length, Some(10));
        assert_eq!(column.scale, Some(2));
    }
    assert_eq!(
        sql(&mut session, "SELECT CAST(0.1+0.2 AS DOUBLE) DIV 1").rows,
        vec![vec![Cell::Int(0)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT 8 DIV 2").rows,
        vec![vec![Cell::Int(4)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT (CAST(7.5 AS DOUBLE)+0e0) % CAST(2 AS DOUBLE)"
        )
        .rows,
        vec![vec![Cell::Float(1.5)]]
    );
}

#[test]
fn division_supports_rows_parameters_and_atomic_writes() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE t(id INT PRIMARY KEY, a INT, b INT, f FLOAT, g FLOAT)",
    );
    sql(
        &mut session,
        "INSERT INTO t VALUES(1,7,2,7,2),(2,-7,2,-7,0),(3,NULL,0,NULL,NULL)",
    );
    let result = sql(
        &mut session,
        "SELECT a%b, a DIV b, a/b, f%g, f DIV g, f/g FROM t WHERE id=1",
    );
    assert_eq!(
        result.rows,
        vec![vec![
            Cell::Int(1),
            Cell::Int(3),
            Cell::Float(3.5),
            Cell::Float(1.0),
            Cell::Int(3),
            Cell::Float(3.5)
        ]]
    );
    assert_eq!(
        result
            .columns
            .iter()
            .map(|column| column.kind.as_str())
            .collect::<Vec<_>>(),
        vec!["int32", "int", "float", "float32", "int", "float32"]
    );
    let prepared = "SELECT ? DIV ?, MOD(?,?)";
    assert_eq!(session.execute(prepared, &[], true).unwrap().parameters, 4);
    assert_eq!(
        session
            .execute(
                prepared,
                &[Cell::Int(-7), Cell::Int(2), Cell::Int(7), Cell::Int(2)],
                false
            )
            .unwrap()
            .rows,
        vec![vec![Cell::Int(-3), Cell::Int(1)]]
    );
    sql(&mut session, "CREATE TABLE dst(a BIGINT)");
    let insert = "INSERT INTO dst VALUES(8 DIV 2),(CAST('-9223372036854775808' AS SIGNED) DIV -1)";
    assert!(session.execute(insert, &[], false).is_err());
    assert!(sql(&mut session, "SELECT a FROM dst").rows.is_empty());
    for invalid in [
        "CREATE VIEW v1 AS SELECT a DIV b AS n FROM t",
        "CREATE VIEW v2 AS SELECT MOD(a,b) AS n FROM t",
        "CREATE VIEW v3 AS SELECT a/b AS n FROM t",
        "CREATE VIEW v4 AS SELECT id FROM t WHERE a%b=0",
    ] {
        assert!(session.execute(invalid, &[], false).is_err(), "{invalid}");
    }
    sql(&mut session, "CREATE TABLE vectors(v VECF32(2))");
    sql(&mut session, "INSERT INTO vectors VALUES('[4,8]')");
    sql(
        &mut session,
        "CREATE VIEW vector_view AS SELECT v/2 AS n FROM vectors",
    );
    assert_eq!(
        sql(&mut session, "SELECT n FROM vector_view").rows,
        vec![vec![Cell::Vector(vec![2.0, 4.0])]]
    );
}

#[test]
fn division_by_zero_obeys_dml_context_and_statement_atomicity() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE src(id INT PRIMARY KEY, a BIGINT, b BIGINT)",
        "CREATE TABLE dst(id INT PRIMARY KEY, a BIGINT)",
        "INSERT INTO src VALUES(1,4,2),(2,8,0),(3,NULL,0)",
    ] {
        sql(&mut session, statement);
    }
    for statement in [
        "INSERT INTO dst VALUES(1,4 DIV 0)",
        "INSERT INTO dst VALUES(1,4 DIV 2),(2,4 DIV 0)",
        "INSERT INTO dst SELECT id,a DIV b FROM src",
        "UPDATE src SET a=4 DIV 0 WHERE id=1",
        "UPDATE src SET a=12 WHERE 4 DIV 0=1",
        "DELETE FROM src WHERE 4 DIV 0=1",
        "INSERT INTO dst VALUES(1,MOD(4,0))",
        "INSERT INTO dst VALUES(1,4/0)",
        "INSERT INTO dst VALUES(1,4.5 DIV 0)",
        "INSERT INTO dst VALUES(1,MOD(4.5,0))",
        "INSERT INTO dst VALUES(1,4.5/0)",
    ] {
        assert_eq!(
            session.execute(statement, &[], false).unwrap_err().code,
            1365,
            "{statement}"
        );
    }
    assert!(sql(&mut session, "SELECT * FROM dst").rows.is_empty());
    assert_eq!(
        sql(&mut session, "SELECT a FROM src WHERE id=1").rows,
        vec![vec![Cell::Int(4)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT 4 DIV 0, NULL DIV 0").rows,
        vec![vec![Cell::Null, Cell::Null]]
    );
    assert_eq!(
        sql(&mut session, "SELECT 4.5 DIV 0,4.5%0,4.5/0,NULL/0.0").rows,
        vec![vec![Cell::Null; 4]]
    );
    sql(&mut session, "INSERT INTO dst VALUES(2,NULL DIV 0)");
    assert_eq!(
        sql(&mut session, "UPDATE src SET a=4 DIV 0 WHERE id=99").affected,
        0
    );
    assert_eq!(
        sql(
            &mut session,
            "INSERT INTO dst SELECT id+10,4 DIV 0 FROM src WHERE id=99"
        )
        .affected,
        0
    );
    sql(
        &mut session,
        "INSERT INTO dst SELECT id+10,a DIV b FROM src WHERE id=3",
    );
    sql(&mut session, "BEGIN");
    sql(&mut session, "INSERT INTO dst VALUES(20,7)");
    assert_eq!(
        session
            .execute("INSERT INTO dst VALUES(21,1),(22,1%0)", &[], false)
            .unwrap_err()
            .code,
        1365
    );
    assert_eq!(
        sql(&mut session, "SELECT id FROM dst WHERE id>=20").rows,
        vec![vec![Cell::Int(20)]]
    );
    sql(&mut session, "COMMIT");
    assert_eq!(
        sql(&mut session, "SELECT id FROM dst ORDER BY id").rows,
        vec![vec![Cell::Int(2)], vec![Cell::Int(13)], vec![Cell::Int(20)]]
    );
}

#[test]
fn division_results_follow_integer_target_assignment_and_strict_bounds() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE source(id INT PRIMARY KEY,n INT,d INT,f DOUBLE)",
        "INSERT INTO source VALUES(1,7,2,7),(2,-7,2,-7),(3,149,100,149),(4,150,100,150)",
        "CREATE TABLE assigned(id INT PRIMARY KEY,q INT,r INT,fr INT)",
    ] {
        sql(&mut session, statement);
    }
    let insert = "INSERT INTO assigned SELECT id,n/d,n%d,f%d FROM source ORDER BY id";
    session.execute(insert, &[], true).unwrap();
    assert!(sql(&mut session, "SELECT id FROM assigned").rows.is_empty());
    assert_eq!(sql(&mut session, insert).affected, 4);
    assert_eq!(
        sql(&mut session, "SELECT id,q,r,fr FROM assigned ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(4), Cell::Int(1), Cell::Int(1)],
            vec![Cell::Int(2), Cell::Int(-4), Cell::Int(-1), Cell::Int(-1)],
            vec![Cell::Int(3), Cell::Int(1), Cell::Int(49), Cell::Int(49)],
            vec![Cell::Int(4), Cell::Int(2), Cell::Int(50), Cell::Int(50)],
        ]
    );

    sql(&mut session, "ALTER TABLE source ADD COLUMN q INT");
    sql(&mut session, "UPDATE source SET q=n/d");
    assert_eq!(
        sql(&mut session, "SELECT q FROM source ORDER BY id").rows,
        vec![
            vec![Cell::Int(4)],
            vec![Cell::Int(-4)],
            vec![Cell::Int(1)],
            vec![Cell::Int(2)],
        ]
    );
    sql(&mut session, "CREATE TABLE constants(q INT)");
    sql(&mut session, "INSERT INTO constants VALUES(5/2),(5%2)");
    assert_eq!(
        sql(&mut session, "SELECT q FROM constants").rows,
        vec![vec![Cell::Int(3)], vec![Cell::Int(1)]]
    );

    for statement in [
        "CREATE TABLE small(v TINYINT)",
        "CREATE TABLE bounds(id INT PRIMARY KEY,n INT)",
        "INSERT INTO bounds VALUES(1,254),(2,255)",
    ] {
        sql(&mut session, statement);
    }
    let error = session
        .execute(
            "INSERT INTO small SELECT n/2 FROM bounds ORDER BY id",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!((error.code, error.state), (1690, "22001"));
    assert!(sql(&mut session, "SELECT v FROM small").rows.is_empty());
    sql(&mut session, "CREATE TABLE unsigned_target(v INT UNSIGNED)");
    assert!(
        session
            .execute("INSERT INTO unsigned_target SELECT -1/2", &[], false)
            .is_err()
    );
    assert!(
        sql(&mut session, "SELECT v FROM unsigned_target")
            .rows
            .is_empty()
    );
}
