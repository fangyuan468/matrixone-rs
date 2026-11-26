mod common;
use common::{Fixture, sql};
use mors_kernel::engine::Cell;

#[test]
fn preparation_and_execution_share_dml_schema_and_expression_errors() {
    let f = Fixture::new();
    let mut s = f.session();
    sql(
        &mut s,
        "CREATE TABLE words(id INT PRIMARY KEY,s VARCHAR(8),v VECF32(2),n DECIMAL(8,2))",
    );
    sql(&mut s, "CREATE VIEW word_view AS SELECT id,s FROM words");
    for query in [
        "UPDATE absent SET s='x'",
        "DELETE FROM absent",
        "INSERT INTO absent VALUES('x')",
        "UPDATE words SET absent='x'",
        "UPDATE words SET s=substring(absent,1)",
        "UPDATE words SET s=repeat(s,1,2)",
        "UPDATE words SET s=v",
        "INSERT INTO words(s) SELECT v FROM words WHERE 1=0",
        "INSERT INTO words(s) VALUES(CAST('[1,2]' AS VECF32(2)))",
        "UPDATE words SET s='a',s='b'",
        "UPDATE words SET s='x' WHERE absent=1",
        "DELETE FROM words WHERE substring(absent,1)='x'",
        "UPDATE words AS w SET s=substring(other.s,1)",
        "DELETE FROM words AS w WHERE other.s='x'",
        "INSERT INTO word_view VALUES(1,'x')",
        "UPDATE word_view SET s='x'",
        "DELETE FROM word_view",
    ] {
        let executed = s.execute(query, &[], false).unwrap_err();
        let prepared = s.execute(query, &[], true).unwrap_err();
        assert_eq!(
            (prepared.code, prepared.state, &prepared.message),
            (executed.code, executed.state, &executed.message),
            "{query}"
        );
    }
    assert!(sql(&mut s, "SELECT * FROM words").rows.is_empty());
    for query in [
        "UPDATE words AS w SET w.s=substring(w.s,1)",
        "DELETE FROM words AS w WHERE w.s='x'",
    ] {
        s.execute(query, &[], true).unwrap();
    }
}

#[test]
fn prepare_does_not_evaluate_values_mutate_transactions_or_allocate_sequences() {
    let f = Fixture::new();
    let mut s = f.session();
    sql(
        &mut s,
        "CREATE TABLE words(id BIGINT PRIMARY KEY AUTO_INCREMENT,s VARCHAR(8),n BIGINT)",
    );
    sql(&mut s, "BEGIN");
    sql(&mut s, "INSERT INTO words(s,n) VALUES('kept',1)");
    for (query, count) in [
        ("INSERT INTO words(s) VALUES(REPEAT('x',99))", 0),
        ("INSERT INTO words(n) VALUES(1/0)", 0),
        ("INSERT INTO words(n) SELECT X'FFFFFFFFFFFFFFFFFF'", 0),
        ("UPDATE words SET s=REPEAT('x',99),n=1/0", 0),
        ("DELETE FROM words WHERE 1/0=0", 0),
        ("UPDATE words SET s=REPEAT(?,?) WHERE id=?", 3),
    ] {
        let reply = s.execute(query, &[], true).unwrap();
        assert_eq!(reply.parameters, count, "{query}");
        assert!(reply.in_transaction);
        assert_eq!(reply.affected, 0);
        assert_eq!(reply.insert_id, 0);
        assert_eq!(
            sql(&mut s, "SELECT id,s,n FROM words").rows,
            vec![vec![Cell::Int(1), Cell::Text("kept".into()), Cell::Int(1)]]
        );
    }
    sql(&mut s, "INSERT INTO words(s,n) VALUES('next',2)");
    assert_eq!(
        sql(&mut s, "SELECT MAX(id) FROM words").rows,
        vec![vec![Cell::Int(2)]]
    );
    sql(&mut s, "ROLLBACK");
    assert!(sql(&mut s, "SELECT * FROM words").rows.is_empty());
}

#[test]
fn sql_prepared_dml_rebinds_actual_values_schema_and_temporary_sources() {
    let f = Fixture::new();
    let mut a = f.session();
    let mut b = f.session();
    sql(
        &mut a,
        "CREATE TABLE words(id INT PRIMARY KEY,s VARCHAR(8))",
    );
    sql(&mut a, "INSERT INTO words VALUES(1,'durable')");
    sql(
        &mut a,
        "CREATE TEMPORARY TABLE words(id INT PRIMARY KEY,s VARCHAR(8))",
    );
    sql(&mut a, "INSERT INTO words VALUES(1,'temp')");
    sql(
        &mut a,
        "PREPARE change_word FROM 'UPDATE words AS w SET w.s=repeat(?,?) WHERE w.id=?'",
    );
    sql(&mut a, "SET @v='中',@n=2,@id=1");
    sql(&mut a, "BEGIN");
    sql(&mut a, "EXECUTE change_word USING @v,@n,@id");
    assert_eq!(
        sql(&mut a, "SELECT s FROM words").rows,
        vec![vec![Cell::Text("中中".into())]]
    );
    assert_eq!(
        sql(&mut b, "SELECT s FROM words").rows,
        vec![vec![Cell::Text("durable".into())]]
    );
    sql(&mut a, "SET @n=99");
    assert!(
        a.execute("EXECUTE change_word USING @v,@n,@id", &[], false)
            .is_err()
    );
    assert_eq!(
        sql(&mut a, "SELECT s FROM words").rows,
        vec![vec![Cell::Text("中中".into())]]
    );
    sql(&mut a, "ROLLBACK");
    assert_eq!(
        sql(&mut a, "SELECT s FROM words").rows,
        vec![vec![Cell::Text("temp".into())]]
    );
    sql(&mut a, "DROP TABLE words");
    sql(&mut a, "SET @n=1");
    sql(&mut a, "EXECUTE change_word USING @v,@n,@id");
    assert_eq!(
        sql(&mut b, "SELECT s FROM words").rows,
        vec![vec![Cell::Text("中".into())]]
    );
    sql(&mut b, "ALTER TABLE words DROP COLUMN s");
    assert!(
        a.execute("EXECUTE change_word USING @v,@n,@id", &[], false)
            .is_err()
    );
    assert_eq!(
        sql(&mut a, "SELECT id FROM words").rows,
        vec![vec![Cell::Int(1)]]
    );
}

#[test]
fn invalid_sql_prepare_does_not_register_or_replace_a_statement() {
    let f = Fixture::new();
    let mut s = f.session();
    sql(&mut s, "CREATE TABLE words(s VARCHAR(8),n INT DEFAULT 2)");
    sql(
        &mut s,
        "PREPARE change_word FROM 'UPDATE words SET s=repeat(?,n)'",
    );
    assert_eq!(
        s.execute(
            "PREPARE change_word FROM 'UPDATE words SET s=repeat(absent,n)'",
            &[],
            false
        )
        .unwrap_err()
        .code,
        20301
    );
    assert_eq!(
        s.execute(
            "PREPARE delete_word FROM 'DELETE FROM words WHERE absent=1'",
            &[],
            false
        )
        .unwrap_err()
        .code,
        20301
    );
    assert!(s.execute("EXECUTE delete_word", &[], false).is_err());
    sql(&mut s, "INSERT INTO words(s) VALUES('a')");
    sql(&mut s, "SET @value='b'");
    sql(&mut s, "EXECUTE change_word USING @value");
    assert_eq!(
        sql(&mut s, "SELECT s FROM words").rows,
        vec![vec![Cell::Text("bb".into())]]
    );
    s.execute("UPDATE words SET n=DEFAULT,s=DEFAULT", &[], true)
        .unwrap();
    assert_eq!(
        sql(&mut s, "SELECT s,n FROM words").rows,
        vec![vec![Cell::Text("bb".into()), Cell::Int(2)]]
    );
}

#[test]
fn prepared_string_writes_recheck_privileges_before_schema_diagnostics() {
    let f = Fixture::new();
    let engine = f.engine.as_ref().unwrap();
    let mut root = f.session();
    sql(
        &mut root,
        "CREATE ACCOUNT app ADMIN_NAME admin IDENTIFIED BY 'synthetic'",
    );
    let tenant = engine
        .internal_account_admin("app", "admin")
        .unwrap()
        .unwrap()
        .tenant;
    let mut admin = engine.session_for_tenant(tenant).unwrap();
    sql(&mut admin, "CREATE ROLE r");
    sql(
        &mut admin,
        "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
    );
    sql(
        &mut admin,
        "CREATE TABLE words(id INT PRIMARY KEY,s VARCHAR(8))",
    );
    sql(&mut admin, "INSERT INTO words VALUES(1,'kept')");
    let identity = engine
        .internal_account_user("app", "u", None)
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(identity).unwrap();
    for prepare in [false, true] {
        assert_eq!(
            user.execute("UPDATE words SET s=substring(absent,1)", &[], prepare)
                .unwrap_err()
                .code,
            20101
        );
    }
    sql(&mut admin, "GRANT UPDATE ON TABLE default.words TO r");
    sql(
        &mut user,
        "PREPARE change_word FROM 'UPDATE words SET s=repeat(?,2) WHERE id=1'",
    );
    sql(&mut user, "SET @value='a'");
    sql(&mut admin, "REVOKE UPDATE ON TABLE default.words FROM r");
    assert_eq!(
        user.execute("EXECUTE change_word USING @value", &[], false)
            .unwrap_err()
            .code,
        20101
    );
    assert_eq!(
        sql(&mut admin, "SELECT s FROM words").rows,
        vec![vec![Cell::Text("kept".into())]]
    );
    sql(&mut admin, "GRANT UPDATE ON TABLE default.words TO r");
    sql(&mut user, "EXECUTE change_word USING @value");
    assert_eq!(
        sql(&mut admin, "SELECT s FROM words").rows,
        vec![vec![Cell::Text("aa".into())]]
    );
}

#[test]
fn delete_limit_rechecks_privileges_and_cancellation() {
    use std::sync::atomic::Ordering;

    let f = Fixture::new();
    let engine = f.engine.as_ref().unwrap();
    let mut root = f.session();
    sql(
        &mut root,
        "CREATE ACCOUNT app ADMIN_NAME admin IDENTIFIED BY 'synthetic'",
    );
    let tenant = engine
        .internal_account_admin("app", "admin")
        .unwrap()
        .unwrap()
        .tenant;
    let mut admin = engine.session_for_tenant(tenant).unwrap();
    sql(&mut admin, "CREATE ROLE r");
    sql(
        &mut admin,
        "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
    );
    sql(&mut admin, "CREATE TABLE items(id INT PRIMARY KEY)");
    sql(&mut admin, "INSERT INTO items VALUES(1),(2)");
    let identity = engine
        .internal_account_user("app", "u", None)
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(identity).unwrap();
    for prepare in [false, true] {
        assert_eq!(
            user.execute("DELETE FROM items LIMIT 0", &[], prepare)
                .unwrap_err()
                .code,
            20101
        );
    }
    sql(&mut admin, "GRANT DELETE ON TABLE default.items TO r");
    sql(
        &mut user,
        "PREPARE remove_item FROM 'DELETE FROM items LIMIT ?'",
    );
    sql(&mut user, "SET @limit=1");
    user.cancel.store(true, Ordering::Relaxed);
    assert_eq!(
        user.execute("DELETE FROM items LIMIT 1", &[], false)
            .unwrap_err()
            .code,
        1317
    );
    user.cancel.store(false, Ordering::Relaxed);
    sql(&mut admin, "REVOKE DELETE ON TABLE default.items FROM r");
    assert_eq!(
        user.execute("EXECUTE remove_item USING @limit", &[], false)
            .unwrap_err()
            .code,
        20101
    );
    assert_eq!(
        sql(&mut admin, "SELECT count(*) FROM items").rows,
        vec![vec![Cell::Int(2)]]
    );
}
