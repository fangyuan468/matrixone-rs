mod common;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};
use std::sync::atomic::Ordering;

#[test]
fn explicit_ddl_shares_transaction_visibility_rollback_and_commit() {
    let mut fixture = Fixture::new();
    let mut a = fixture.session();
    let mut b = fixture.session();
    assert_eq!(sql(&mut a, "CREATE DATABASE d").affected, 1);
    assert_eq!(sql(&mut a, "CREATE DATABASE IF NOT EXISTS d").affected, 0);
    for s in [&mut a, &mut b] {
        sql(s, "USE d");
    }
    sql(
        &mut a,
        "CREATE TABLE base(id INT PRIMARY KEY,a INT,UNIQUE KEY ua(a))",
    );
    sql(&mut a, "INSERT INTO base VALUES(1,10),(2,20)");
    sql(&mut a, "CREATE VIEW existing AS SELECT id FROM base");

    let begin = sql(&mut a, "BEGIN");
    assert!(begin.autocommit && begin.in_transaction);
    sql(&mut a, "INSERT INTO base VALUES(3,30)");
    sql(&mut a, "CREATE DATABASE pending_db");
    sql(
        &mut a,
        "CREATE TABLE pending_db.new_table(id INT PRIMARY KEY AUTO_INCREMENT)",
    );
    sql(&mut a, "INSERT INTO pending_db.new_table VALUES(NULL)");
    sql(&mut a, "ALTER TABLE base ADD b INT");
    sql(&mut a, "CREATE VIEW pending_view AS SELECT id FROM base");
    sql(&mut a, "CREATE INDEX ix ON base(a)");
    sql(&mut a, "DROP INDEX ua ON base");
    sql(&mut a, "INSERT INTO base(id,a) VALUES(4,10)");
    sql(&mut a, "DROP VIEW existing");
    assert_eq!(sql(&mut a, "SELECT id FROM base ORDER BY id").rows.len(), 4);
    assert_eq!(sql(&mut b, "SELECT id FROM base ORDER BY id").rows.len(), 2);
    assert_eq!(
        sql(&mut a, "SELECT id FROM pending_db.new_table").rows,
        vec![vec![Cell::Int(1)]]
    );
    assert!(
        b.execute("SELECT id FROM pending_db.new_table", &[], false)
            .is_err()
    );
    assert_eq!(sql(&mut b, "SELECT id FROM existing").rows.len(), 2);
    assert!(a.execute("SELECT id FROM existing", &[], false).is_err());
    a.cancel.store(true, Ordering::Release);
    assert!(
        a.execute("CREATE TABLE cancelled(id INT)", &[], false)
            .is_err()
    );
    a.cancel.store(false, Ordering::Release);
    let rollback = sql(&mut a, "ROLLBACK");
    assert!(rollback.autocommit && !rollback.in_transaction);
    assert_eq!(sql(&mut a, "SELECT id FROM base ORDER BY id").rows.len(), 2);
    assert_eq!(sql(&mut a, "SELECT id FROM existing").rows.len(), 2);
    assert!(
        a.execute("SELECT id FROM pending_view", &[], false)
            .is_err()
    );
    assert!(a.execute("SELECT b FROM base", &[], false).is_err());
    assert!(a.execute("USE pending_db", &[], false).is_err());
    assert_eq!(
        a.execute("INSERT INTO base VALUES(3,10)", &[], false)
            .unwrap_err()
            .code,
        1062
    );

    sql(&mut a, "BEGIN");
    sql(&mut a, "DROP DATABASE d");
    assert_eq!(
        sql(&mut a, "SELECT DATABASE()").rows,
        vec![vec![Cell::Text(String::new())]]
    );
    assert_eq!(sql(&mut b, "SELECT id FROM base").rows.len(), 2);
    sql(&mut a, "ROLLBACK");
    sql(&mut a, "USE d");
    assert_eq!(sql(&mut a, "SELECT id FROM base").rows.len(), 2);

    sql(&mut a, "BEGIN");
    sql(&mut a, "CREATE TABLE committed(id INT PRIMARY KEY)");
    assert_eq!(
        a.execute("CREATE TABLE committed(id INT)", &[], false)
            .unwrap_err()
            .code,
        1050
    );
    sql(&mut a, "INSERT INTO committed VALUES(7)");
    sql(&mut a, "DROP INDEX ua ON base");
    sql(&mut a, "INSERT INTO base VALUES(3,10)");
    sql(&mut a, "COMMIT");
    assert_eq!(
        sql(&mut b, "SELECT id FROM committed").rows,
        vec![vec![Cell::Int(7)]]
    );
    assert_eq!(sql(&mut b, "SELECT id FROM base").rows.len(), 3);
    drop((a, b));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut a = fixture.session();
    sql(&mut a, "USE d");
    assert_eq!(
        sql(&mut a, "SELECT id FROM committed").rows,
        vec![vec![Cell::Int(7)]]
    );
    sql(&mut a, "INSERT INTO base VALUES(4,10)");
}

#[test]
fn explicit_ddl_preserves_authorization_and_transaction_after_denial() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = fixture.session();
    for statement in [
        "CREATE DATABASE d",
        "CREATE TABLE d.t(a INT,KEY ix(a))",
        "CREATE ROLE r",
        "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
        "GRANT SELECT ON TABLE d.t TO r",
    ] {
        sql(&mut admin, statement);
    }
    let identity = engine
        .internal_account_user("sys", "u", None)
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(identity).unwrap();
    sql(&mut user, "BEGIN");
    assert_eq!(
        user.execute("DROP INDEX ix ON d.t", &[], false)
            .unwrap_err()
            .code,
        20101
    );
    assert!(sql(&mut user, "SELECT a FROM d.t").in_transaction);
    sql(&mut user, "ROLLBACK");
    assert_eq!(sql(&mut admin, "SHOW INDEX FROM d.t").rows.len(), 1);
}
