mod common;
#[path = "common/physical.rs"]
#[allow(dead_code)]
mod physical;
use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};
#[cfg(not(feature = "rocks-sql"))]
use redb::TableDefinition;

#[test]
fn float32_rounding_comparison_arithmetic_and_transactions() {
    let mut f = Fixture::new();
    let mut s = f.session();
    sql(
        &mut s,
        "CREATE TABLE t(id INT PRIMARY KEY,x FLOAT,y FLOAT,d DOUBLE,v VECF32(2))",
    );
    sql(
        &mut s,
        "INSERT INTO t VALUES(1,0.1,0.1,0.1,'[1,2]'),(2,16777217,16777217,16777217,'[2,3]'),(3,-0.0,0.0,0.0,NULL),(4,NULL,NULL,NULL,NULL)",
    );
    let values = sql(&mut s, "SELECT x FROM t ORDER BY id");
    assert_eq!(values.columns[0].kind, "float32");
    assert_eq!(values.rows[0][0], Cell::Float(f64::from(0.1_f32)));
    assert_eq!(values.rows[1][0], Cell::Float(16777216.0));
    assert!(matches!(values.rows[2][0], Cell::Float(v) if v == 0.0 && v.is_sign_negative()));
    assert_eq!(values.rows[3][0], Cell::Null);
    let empty = sql(&mut s, "SELECT x FROM t WHERE id=999");
    assert_eq!(empty.columns[0].kind, "float32");
    assert!(empty.rows.is_empty());
    assert_eq!(
        sql(&mut s, "SELECT id FROM t WHERE x=0.1").rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(&mut s, "SELECT id FROM t WHERE x=0.10000000001").rows,
        vec![vec![Cell::Int(1)]]
    );
    assert!(
        sql(&mut s, "SELECT id FROM t WHERE x=16777217")
            .rows
            .is_empty()
    );
    assert_eq!(
        sql(&mut s, "SELECT id FROM t WHERE x=d").rows,
        vec![vec![Cell::Int(3)]]
    );
    assert_eq!(
        sql(&mut s, "SELECT id FROM t WHERE x=y ORDER BY id")
            .rows
            .len(),
        3
    );
    assert_eq!(
        sql(&mut s, "SELECT id FROM t WHERE x=0").rows,
        vec![vec![Cell::Int(3)]]
    );
    let parameter = s
        .execute(
            "SELECT id FROM t WHERE x=?",
            &[Cell::Float(16777217.0)],
            false,
        )
        .unwrap();
    assert_eq!(parameter.rows, vec![vec![Cell::Int(2)]]);
    let sum = sql(
        &mut s,
        "SELECT x+y AS a,x+d AS b,x+1 AS c,v*x AS v FROM t WHERE id=1",
    );
    assert_eq!(
        sum.columns
            .iter()
            .map(|c| c.kind.as_str())
            .collect::<Vec<_>>(),
        vec!["float32", "float", "float", "vector"]
    );
    assert_eq!(
        sum.rows[0],
        vec![
            Cell::Float(f64::from(0.2_f32)),
            Cell::Float(f64::from(0.1_f32) + 0.1),
            Cell::Float(f64::from(0.1_f32) + 1.0),
            Cell::Vector(vec![0.1, 0.2])
        ]
    );
    sql(&mut s, "BEGIN");
    sql(&mut s, "UPDATE t SET x=1.00000006 WHERE id=1");
    let changed = sql(&mut s, "SELECT x FROM t WHERE id=1").rows;
    assert_eq!(changed[0][0], Cell::Float(f64::from(1.00000006_f64 as f32)));
    let overflow = s
        .execute("UPDATE t SET x=3.5e38 WHERE id=1", &[], false)
        .unwrap_err();
    assert_eq!(
        (overflow.code, overflow.state, overflow.message.as_str()),
        (
            1690,
            "22001",
            "data out of range: data type float32, value '3.5e+38'"
        )
    );
    assert_eq!(sql(&mut s, "SELECT x FROM t WHERE id=1").rows, changed);
    sql(&mut s, "ROLLBACK");
    assert_eq!(
        sql(&mut s, "SELECT x FROM t WHERE id=1").rows[0][0],
        values.rows[0][0]
    );
    sql(&mut s, "BEGIN");
    for (input, expected) in [
        ("1.25", 1.25_f32),
        ("bad", 0.0),
        ("12.5junk", 12.5),
        (" 1.2 ", 1.2),
        ("3.5e38", f32::MAX),
        ("-3.5e38", -f32::MAX),
        ("1e-50", 0.0),
        ("1e+", 1.0),
        ("1.2.3", 1.2),
        ("1_2", 1.0),
        ("-.x", 0.0),
        ("1e999", f32::MAX),
    ] {
        s.execute(
            "UPDATE t SET x=? WHERE id=1",
            &[Cell::Text(input.into())],
            false,
        )
        .unwrap();
        assert_eq!(
            sql(&mut s, "SELECT x FROM t WHERE id=1").rows[0][0],
            Cell::Float(f64::from(expected)),
            "{input}"
        );
    }
    assert!(
        s.execute("UPDATE t SET x='NaN' WHERE id=1", &[], false)
            .is_err()
    );
    assert!(
        s.execute("UPDATE t SET x='Nanny' WHERE id=1", &[], false)
            .is_err()
    );
    assert!(
        s.execute("UPDATE t SET x='0x1p2' WHERE id=1", &[], false)
            .is_err()
    );
    sql(&mut s, "ROLLBACK");
    drop(s);
    f.engine.take();
    f.engine = Some(Engine::open(&f.path).unwrap());
    let mut s = f.session();
    assert_eq!(sql(&mut s, "SELECT x FROM t ORDER BY id").rows, values.rows);
}

#[test]
fn real_columns_share_double_assignment_and_membership() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE real_values(a INT,b REAL,c VARCHAR(10))",
    );
    sql(
        &mut session,
        "INSERT INTO real_values VALUES(1,1,'a'),(2,2,'b'),(NULL,2,'b')",
    );
    let values = sql(&mut session, "SELECT b FROM real_values");
    assert_eq!(values.columns[0].kind, "float");
    assert_eq!(
        (values.columns[0].length, values.columns[0].scale),
        (None, None)
    );
    assert_eq!(
        values.rows,
        vec![
            vec![Cell::Float(1.0)],
            vec![Cell::Float(2.0)],
            vec![Cell::Float(2.0)],
        ]
    );
    for (expression, expected) in [
        ("(1,1,'a') IN (SELECT a,b,c FROM real_values)", 1),
        ("(1,2,'a') IN (SELECT a,b,c FROM real_values)", 0),
        (
            "(1,1,'a') IN (SELECT b,a,c FROM real_values WHERE a IS NOT NULL)",
            1,
        ),
        ("(1,2,'a') IN (SELECT b,a,c FROM real_values LIMIT 2)", 0),
    ] {
        let result = sql(&mut session, &format!("SELECT {expression}"));
        assert_eq!(result.rows, vec![vec![Cell::Int(expected)]], "{expression}");
    }

    let rounded = sql(&mut session, "CREATE TABLE real_rounded(v REAL(6,2))");
    assert_eq!(rounded.affected, 0);
    sql(&mut session, "INSERT INTO real_rounded VALUES(6.254)");
    let value = sql(&mut session, "SELECT v,CAST(v AS REAL) FROM real_rounded");
    assert_eq!(
        value
            .columns
            .iter()
            .map(|column| (column.kind.as_str(), column.length, column.scale))
            .collect::<Vec<_>>(),
        vec![("float", Some(6), Some(2)), ("float", None, None)],
    );
    assert_eq!(value.rows, vec![vec![Cell::Float(6.25), Cell::Float(6.25)]]);
    assert!(
        session
            .execute("CREATE TABLE invalid_real(v REAL(2,3))", &[], false)
            .is_err()
    );

    drop(session);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    assert_eq!(
        sql(&mut session, "SELECT v FROM real_rounded").rows,
        vec![vec![Cell::Float(6.25)]]
    );
}

fn version(f: &mut Fixture) -> u64 {
    f.engine.take();
    let value = physical::format_version(&f.path);
    f.engine = Some(Engine::open(&f.path).unwrap());
    value
}

#[test]
fn float32_format_upgrade_is_transactional_and_monotonic() {
    let mut f = Fixture::new();
    let mut s = f.session();
    sql(&mut s, "CREATE TABLE legacy(id INT PRIMARY KEY)");
    sql(&mut s, "BEGIN");
    sql(&mut s, "CREATE TABLE temporary_float(x FLOAT)");
    sql(&mut s, "ROLLBACK");
    assert!(
        s.execute("SELECT * FROM temporary_float", &[], false)
            .is_err()
    );
    assert!(
        s.execute("CREATE TABLE legacy(x FLOAT)", &[], false)
            .is_err()
    );
    sql(&mut s, "CREATE TABLE IF NOT EXISTS legacy(x FLOAT)");
    drop(s);
    assert_eq!(version(&mut f), 67);
    let mut s = f.session();
    sql(&mut s, "CREATE TABLE f(x FLOAT)");
    drop(s);
    assert_eq!(version(&mut f), 67);
    assert!(!f.path.join("sequences.redb").exists());
    let mut s = f.session();
    sql(&mut s, "DROP TABLE f");
    sql(&mut s, "CREATE TABLE v(v VECF64(1))");
    drop(s);
    assert_eq!(version(&mut f), 67);
    f.engine.take();
    #[cfg(not(feature = "rocks-sql"))]
    {
        let db = redb::Database::open(f.path.join("mors.redb")).unwrap();
        let tx = db.begin_write().unwrap();
        tx.open_table(TableDefinition::<&str, u64>::new("format"))
            .unwrap()
            .insert("version", 78)
            .unwrap();
        tx.commit().unwrap();
        drop(db);
    }
    #[cfg(feature = "rocks-sql")]
    physical::open(&f.path)
        .put(physical::key("format", b"version"), 78u64.to_le_bytes())
        .unwrap();
    assert!(
        Engine::open(&f.path).is_err(),
        "future format must be rejected"
    );
}
