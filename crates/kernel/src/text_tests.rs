use crate::engine::{Cell, Engine, Session};
use std::{fs, path::PathBuf, time::SystemTime};

fn sql(session: &mut Session, statement: &str) -> crate::engine::Reply {
    session.execute(statement, &[], false).unwrap()
}

fn path(name: &str) -> PathBuf {
    let nonce = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!("mors-text-{name}-{}-{nonce}", std::process::id()))
}

#[test]
fn text_metadata_casts_and_arithmetic() {
    let path = path("casts");
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY,c TEXT)");
    sql(
        &mut session,
        "INSERT INTO t VALUES(1,'2'),(2,'111.222333344445556667777888899999000008998'),(3,'2020-01-01 13:10:59.999999')",
    );

    let reply = sql(&mut session, "SELECT c,c+1,SUBSTR(c,1,3) FROM t WHERE id=1");
    assert_eq!(reply.columns[0].length, Some(0));
    assert_eq!(reply.columns[2].length, Some(0));
    let literals = sql(&mut session, "SELECT '科技', '', NULL");
    assert_eq!(literals.columns[0].kind, "varchar");
    assert_eq!(literals.columns[0].length, Some(2));
    assert_eq!(literals.columns[1].kind, "char");
    assert_eq!(literals.columns[1].length, Some(0));
    assert_eq!(literals.columns[2].length, None);
    let prepared = session.execute("SELECT '科技', ''", &[], true).unwrap();
    assert_eq!(prepared.columns[0].length, Some(2));
    assert_eq!(prepared.columns[1].length, Some(0));
    assert_eq!(
        reply.rows,
        vec![vec![
            Cell::Text("2".into()),
            Cell::Float(3.0),
            Cell::Text("2".into()),
        ]]
    );
    let reply = sql(&mut session, "SELECT c FROM t WHERE id=2");
    assert_eq!(
        reply.rows,
        vec![vec![Cell::Text(
            "111.222333344445556667777888899999000008998".into(),
        )]]
    );

    for target in ["CHAR", "VARCHAR"] {
        let reply = sql(
            &mut session,
            &format!("SELECT CAST(c AS {target}) FROM t WHERE id=1"),
        );
        assert_eq!(reply.columns[0].name, "cast(c as varchar)");
        assert_eq!(reply.columns[0].length, None);
        assert_eq!(reply.rows, vec![vec![Cell::Text("2".into())]]);
    }
    for target in ["CHAR(1)", "VARCHAR(1)"] {
        let error = session
            .execute(
                &format!("SELECT CAST(c AS {target}) FROM t WHERE id=2"),
                &[],
                false,
            )
            .unwrap_err();
        assert_eq!(error.code, 20101);
        assert!(error.message.contains("Can't cast column from TEXT type"));
        assert!(error.message.contains("Dest length 1"));
    }
    let reply = sql(
        &mut session,
        "SELECT CAST(CAST(REPEAT('x',255) AS TEXT) AS CHAR(255))",
    );
    assert_eq!(reply.rows, vec![vec![Cell::Text("x".repeat(255))]]);
    let error = session
        .execute(
            "SELECT CAST(CAST(REPEAT('x',255) AS TEXT) AS CHAR(254))",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!(error.code, 20101);
    let reply = sql(
        &mut session,
        "SELECT CAST(c AS TIMESTAMP) FROM t WHERE id=3",
    );
    assert_eq!(reply.columns[0].name, "cast(c as timestamp)");
    assert_eq!(reply.columns[0].kind, "timestamp");
    assert_eq!(reply.columns[0].scale, Some(0));
    assert_eq!(
        reply.rows,
        vec![vec![Cell::Timestamp("2020-01-01 13:11:00.000000".into(),)]]
    );

    let error = session
        .execute("CREATE TABLE bad(c TEXT PRIMARY KEY)", &[], false)
        .unwrap_err();
    assert_eq!(error.message, "not supported: text type in primary key");
    let error = session
        .execute("DROP TABLE absent", &[], false)
        .unwrap_err();
    assert_eq!(error.message, "no such table default.absent");

    drop(session);
    drop(engine);
    fs::remove_dir_all(path).unwrap();
}

#[test]
fn update_limit_is_bound_and_atomic() {
    let path = path("update-limit");
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    sql(&mut session, "CREATE TABLE t(a TEXT,b INT PRIMARY KEY)");
    sql(&mut session, "INSERT INTO t VALUES('1',1),('1',2)");
    sql(&mut session, "UPDATE t SET a=2 WHERE a='1' LIMIT 1");
    assert_eq!(
        sql(&mut session, "SELECT * FROM t").rows,
        vec![
            vec![Cell::Text("2".into()), Cell::Int(1)],
            vec![Cell::Text("1".into()), Cell::Int(2)],
        ]
    );

    sql(&mut session, "INSERT INTO t VALUES('1',3)");
    sql(&mut session, "UPDATE t SET a='x' WHERE a='1' LIMIT 0");
    let prepared = session
        .execute("UPDATE t SET a=? WHERE a=? LIMIT ?", &[], true)
        .unwrap();
    assert_eq!(prepared.parameters, 3);
    session
        .execute(
            "UPDATE t SET a=? WHERE a=? LIMIT ?",
            &[Cell::Text("a".into()), Cell::Text("1".into()), Cell::Int(1)],
            false,
        )
        .unwrap();
    assert_eq!(
        sql(&mut session, "SELECT * FROM t").rows,
        vec![
            vec![Cell::Text("2".into()), Cell::Int(1)],
            vec![Cell::Text("a".into()), Cell::Int(2)],
            vec![Cell::Text("1".into()), Cell::Int(3)],
        ]
    );
    let error = session
        .execute("UPDATE t SET a='x' WHERE a='1' LIMIT -1", &[], false)
        .unwrap_err();
    assert!(
        error
            .message
            .contains("LIMIT must be a non-negative integer")
    );
    assert_eq!(
        sql(&mut session, "SELECT a FROM t WHERE b=3").rows,
        vec![vec![Cell::Text("1".into())]]
    );
    assert!(
        session
            .execute(
                "UPDATE t SET a='x' RETURNING 1 AS __mors_update_limit",
                &[],
                false,
            )
            .is_err()
    );

    drop(session);
    drop(engine);
    fs::remove_dir_all(path).unwrap();
}

#[test]
fn text_group_right_join_and_union_order() {
    let path = path("set-order");
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    sql(&mut session, "CREATE TABLE t10(a INT,c TEXT)");
    sql(
        &mut session,
        "INSERT INTO t10 VALUES(1,'1'),(1,'2'),(1,'2'),(100,'100'),(10,'false')",
    );
    let reply = sql(&mut session, "SELECT c,count(c) FROM t10 GROUP BY c");
    assert_eq!(reply.columns[0].length, Some(0));
    assert_eq!(
        reply.rows,
        vec![
            vec![Cell::Text("1".into()), Cell::Int(1)],
            vec![Cell::Text("2".into()), Cell::Int(2)],
            vec![Cell::Text("100".into()), Cell::Int(1)],
            vec![Cell::Text("false".into()), Cell::Int(1)],
        ]
    );

    sql(&mut session, "CREATE TABLE t11(a TEXT)");
    sql(
        &mut session,
        "INSERT INTO t11 VALUES('111'),('222'),('333')",
    );
    sql(&mut session, "CREATE TABLE t12(b TEXT)");
    sql(
        &mut session,
        "INSERT INTO t12 VALUES('aaa'),('bbb'),('ccc')",
    );
    let reply = sql(
        &mut session,
        "SELECT * FROM t11 RIGHT JOIN t12 ON t11.a!=t12.b",
    );
    let expected = ["aaa", "bbb", "ccc"]
        .into_iter()
        .flat_map(|right| {
            ["111", "222", "333"]
                .into_iter()
                .map(move |left| vec![Cell::Text(left.into()), Cell::Text(right.into())])
        })
        .collect::<Vec<_>>();
    assert_eq!(reply.rows, expected);

    let union = "SELECT * FROM t11 UNION SELECT * FROM t12 ORDER BY a";
    let prepared = session.execute(union, &[], true).unwrap();
    assert!(prepared.rows.is_empty());
    assert_eq!(prepared.columns[0].length, Some(0));
    let reply = sql(&mut session, union);
    assert_eq!(
        reply.rows,
        ["111", "222", "333", "aaa", "bbb", "ccc"]
            .into_iter()
            .map(|value| vec![Cell::Text(value.into())])
            .collect::<Vec<_>>()
    );
    let reply = sql(
        &mut session,
        "SELECT * FROM t11 UNION ALL SELECT * FROM t12 ORDER BY a",
    );
    assert_eq!(reply.rows.len(), 6);
    let reply = sql(
        &mut session,
        "SELECT * FROM t11 UNION SELECT * FROM t11 ORDER BY a",
    );
    assert_eq!(reply.rows.len(), 3);

    drop(session);
    drop(engine);
    fs::remove_dir_all(path).unwrap();
}
