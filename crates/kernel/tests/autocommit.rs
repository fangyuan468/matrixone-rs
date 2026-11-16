mod common;
use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};

#[test]
fn session_implicit_transactions_commit_rollback_and_repeated_begin() {
    let f = Fixture::new();
    let mut a = f.session();
    let mut b = f.session();
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY)");
    let readonly = sql(
        &mut a,
        "SELECT @@session.transaction_read_only, @@global.transaction_read_only, @@tx_read_only",
    );
    assert_eq!(
        readonly.rows,
        vec![vec![Cell::Int(0), Cell::Int(0), Cell::Int(0)]]
    );
    assert_eq!(
        readonly
            .columns
            .iter()
            .map(|c| (c.name.as_str(), c.kind.as_str()))
            .collect::<Vec<_>>(),
        vec![
            ("@@transaction_read_only", "system_bool"),
            ("@@global.transaction_read_only", "system_bool"),
            ("@@tx_read_only", "system_bool")
        ]
    );
    let set = sql(&mut a, "SET @@session.autocommit=OFF");
    assert!(!set.autocommit && !set.in_transaction);
    let variables = sql(
        &mut a,
        "SELECT @@autocommit, @@session.autocommit, @@global.autocommit",
    );
    assert_eq!(
        variables
            .columns
            .iter()
            .map(|c| (c.name.as_str(), c.kind.as_str()))
            .collect::<Vec<_>>(),
        vec![
            ("@@autocommit", "system_bool"),
            ("@@autocommit", "system_bool"),
            ("@@global.autocommit", "system_bool")
        ]
    );
    assert_eq!(
        variables.rows,
        vec![vec![Cell::Int(0), Cell::Int(0), Cell::Int(1)]]
    );
    assert!(!variables.autocommit && variables.in_transaction);
    let expr = sql(
        &mut a,
        "SELECT @@session.autocommit AS answer, @@autocommit+1",
    );
    assert_eq!(expr.columns[0].name, "answer");
    assert_eq!(expr.columns[0].kind, "system_bool");
    assert_eq!(expr.columns[1].kind, "int");
    assert_eq!(expr.rows, vec![vec![Cell::Int(0), Cell::Int(1)]]);
    // The implicit transaction has only read variables, so B can commit while
    // A retains its earlier empty-table snapshot.
    sql(&mut b, "INSERT INTO t VALUES(100)");
    assert!(sql(&mut a, "SELECT * FROM t").rows.is_empty());
    assert_eq!(
        sql(&mut b, "SELECT * FROM t").rows,
        vec![vec![Cell::Int(100)]]
    );
    sql(&mut a, "ROLLBACK");
    sql(&mut b, "DELETE FROM t");
    sql(&mut a, "INSERT INTO t VALUES(1)");
    assert!(sql(&mut b, "SELECT * FROM t").rows.is_empty());
    let repeated = sql(&mut a, "SET autocommit=0");
    assert!(!repeated.autocommit && !repeated.in_transaction);
    assert_eq!(
        sql(&mut b, "SELECT * FROM t").rows,
        vec![vec![Cell::Int(1)]]
    );
    sql(&mut a, "INSERT INTO t VALUES(2)");
    let rollback = sql(&mut a, "ROLLBACK");
    assert!(!rollback.autocommit && !rollback.in_transaction);
    assert_eq!(
        sql(&mut b, "SELECT * FROM t").rows,
        vec![vec![Cell::Int(1)]]
    );
    sql(&mut a, "INSERT INTO t VALUES(3)");
    sql(&mut a, "BEGIN");
    assert_eq!(
        sql(&mut b, "SELECT * FROM t ORDER BY id").rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(3)]]
    );
    sql(&mut a, "INSERT INTO t VALUES(4)");
    sql(&mut a, "ROLLBACK");
    sql(&mut a, "INSERT INTO t VALUES(5)");
    let enabled = sql(&mut a, "SET autocommit=ON");
    assert!(enabled.autocommit && !enabled.in_transaction);
    sql(&mut a, "BEGIN");
    sql(&mut a, "INSERT INTO t VALUES(6)");
    sql(&mut a, "SET autocommit=1");
    sql(&mut a, "ROLLBACK");
    assert_eq!(
        sql(&mut b, "SELECT * FROM t ORDER BY id").rows,
        vec![
            vec![Cell::Int(1)],
            vec![Cell::Int(3)],
            vec![Cell::Int(5)],
            vec![Cell::Int(6)]
        ]
    );
}

#[test]
fn disabled_autocommit_ddl_disconnect_and_restart() {
    let mut f = Fixture::new();
    let mut a = f.session();
    let mut b = f.session();
    sql(&mut a, "CREATE DATABASE app");
    sql(&mut a, "USE app");
    sql(&mut b, "USE app");
    sql(&mut a, "CREATE TABLE permanent(id INT PRIMARY KEY)");
    sql(&mut a, "SET autocommit=0");
    sql(
        &mut a,
        "CREATE TABLE temporary(id BIGINT PRIMARY KEY AUTO_INCREMENT)",
    );
    sql(&mut a, "INSERT INTO temporary VALUES(NULL)");
    sql(&mut a, "INSERT INTO permanent VALUES(1)");
    assert!(b.execute("SELECT * FROM temporary", &[], false).is_err());
    sql(&mut a, "ROLLBACK");
    assert!(b.execute("SELECT * FROM temporary", &[], false).is_err());
    assert!(sql(&mut b, "SELECT * FROM permanent").rows.is_empty());
    sql(&mut a, "INSERT INTO permanent VALUES(2)");
    assert!(sql(&mut a, "DROP DATABASE app").in_transaction);
    assert_eq!(
        sql(&mut a, "SELECT DATABASE()").rows,
        vec![vec![Cell::Text(String::new())]]
    );
    assert!(sql(&mut b, "SELECT * FROM permanent").rows.is_empty());
    sql(&mut a, "ROLLBACK");
    assert_eq!(
        sql(&mut a, "SELECT DATABASE()").rows,
        vec![vec![Cell::Text(String::new())]]
    );
    sql(&mut a, "USE app");
    assert!(sql(&mut a, "SELECT * FROM permanent").rows.is_empty());
    sql(&mut a, "INSERT INTO permanent VALUES(2)");
    sql(&mut a, "COMMIT");
    sql(&mut a, "INSERT INTO permanent VALUES(3)");
    drop(a);
    assert_eq!(
        sql(&mut b, "SELECT * FROM permanent").rows,
        vec![vec![Cell::Int(2)]]
    );
    drop(b);
    f.engine.take();
    f.engine = Some(Engine::open(&f.path).unwrap());
    let mut s = f.session();
    sql(&mut s, "USE app");
    assert_eq!(
        sql(&mut s, "SELECT * FROM permanent").rows,
        vec![vec![Cell::Int(2)]]
    );
    sql(
        &mut s,
        "CREATE TABLE temporary(id BIGINT PRIMARY KEY AUTO_INCREMENT)",
    );
    assert_eq!(
        sql(&mut s, "INSERT INTO temporary VALUES(NULL)").insert_id,
        1
    );
    sql(&mut s, "SET autocommit=0");
    sql(&mut s, "DROP DATABASE app");
    sql(&mut s, "COMMIT");
    assert_eq!(s.execute("USE app", &[], false).unwrap_err().code, 1049);
}

#[test]
fn oversized_transactional_drop_rolls_back_or_commits_with_pending_writes() {
    let f = Fixture::new();
    let mut a = f.session();
    sql(&mut a, "CREATE DATABASE app");
    sql(&mut a, "USE app");
    sql(&mut a, "CREATE TABLE a_small(id INT PRIMARY KEY)");
    sql(
        &mut a,
        "CREATE TABLE z_large(id INT PRIMARY KEY, value TEXT)",
    );
    sql(&mut a, "CREATE TABLE default.kept(id INT PRIMARY KEY)");
    sql(&mut a, "SET autocommit=0");
    let payload = "x".repeat(65_000);
    for id in 0..260 {
        a.execute(
            "INSERT INTO z_large VALUES(?,?)",
            &[Cell::Int(id), Cell::Text(payload.clone())],
            false,
        )
        .unwrap();
    }
    sql(&mut a, "COMMIT");
    sql(&mut a, "INSERT INTO a_small VALUES(7)");
    sql(&mut a, "DROP DATABASE app");
    assert!(a.execute("SELECT * FROM app.a_small", &[], false).is_err());
    sql(&mut a, "ROLLBACK");
    assert!(sql(&mut a, "SELECT * FROM app.a_small").rows.is_empty());
    assert_eq!(
        sql(&mut a, "SELECT id FROM app.z_large WHERE id=259").rows,
        vec![vec![Cell::Int(259)]]
    );

    sql(&mut a, "INSERT INTO default.kept VALUES(8)");
    sql(&mut a, "DROP DATABASE app");
    sql(&mut a, "COMMIT");
    let mut b = f.session();
    assert_eq!(b.execute("USE app", &[], false).unwrap_err().code, 1049);
    assert_eq!(
        sql(&mut b, "SELECT * FROM default.kept").rows,
        vec![vec![Cell::Int(8)]]
    );
}

#[test]
fn rejected_assignments_never_commit_or_change_the_session() {
    let f = Fixture::new();
    let mut a = f.session();
    let mut b = f.session();
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY)");
    sql(&mut a, "SET autocommit=0");
    sql(&mut a, "INSERT INTO t VALUES(1)");
    for statement in [
        "SET autocommit=2",
        "SET autocommit=foo",
        "SET autocommit=0, sql_mode=''",
        "SET @@global.autocommit=1",
        "SET autocommit=1+0",
    ] {
        assert!(
            a.execute(statement, &[], false).is_err(),
            "accepted {statement}"
        );
        assert!(sql(&mut b, "SELECT * FROM t").rows.is_empty());
    }
    assert!(a.execute("SET autocommit=1", &[], true).is_err());
    sql(&mut a, "ROLLBACK");
    assert!(sql(&mut b, "SELECT * FROM t").rows.is_empty());
    let null = sql(&mut a, "SET autocommit=NULL");
    assert!(null.autocommit && !null.in_transaction);
    for setting in [
        "SET SESSION autocommit=FALSE",
        "SET autocommit=DEFAULT",
        "SET autocommit='ON'",
        "SET autocommit='1'",
    ] {
        sql(&mut a, setting);
    }
}
