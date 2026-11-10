mod common;

use common::{Fixture, sql};
use mors_kernel::engine::Cell;

#[test]
fn sql_prepared_statements_bind_parameters_and_prepare_database() {
    let fixture = Fixture::new();
    let mut a = fixture.session();
    let mut b = fixture.session();
    sql(&mut a, "CREATE DATABASE db1");
    sql(&mut a, "CREATE DATABASE db2");
    sql(&mut a, "USE db1");
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY, note TEXT)");
    sql(&mut a, "INSERT INTO t VALUES(1,'first')");
    sql(
        &mut a,
        "PREPARE findrow FROM SELECT note FROM t WHERE id = ?",
    );
    sql(&mut a, "PREPARE addrow FROM 'INSERT INTO t VALUES(?, ?)'");
    sql(&mut a, "USE db2");
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY, note TEXT)");
    sql(&mut a, "INSERT INTO t VALUES(1,'second')");
    sql(&mut a, "SET @id = 1");
    assert_eq!(
        sql(&mut a, "EXECUTE findrow USING @id").rows,
        vec![vec![Cell::Text("first".into())]]
    );
    assert_eq!(
        sql(&mut a, "SELECT note FROM t WHERE id=1").rows,
        vec![vec![Cell::Text("second".into())]]
    );
    // Parameters are data, never interpolated as SQL; multi-assignment is useful
    // in the upstream PREPARE case and remains local to this session.
    sql(&mut a, "SET @id=2, @note=\"x'); DROP TABLE t; --\"");
    sql(&mut a, "BEGIN");
    sql(&mut a, "EXECUTE addrow USING @id, @note");
    sql(&mut a, "ROLLBACK");
    sql(&mut a, "EXECUTE addrow USING @id, @note");
    assert_eq!(
        sql(&mut a, "EXECUTE findrow USING @id").rows,
        vec![vec![Cell::Text("x'); DROP TABLE t; --".into())]]
    );
    assert!(
        a.execute("EXECUTE addrow USING @id, @note", &[], false)
            .is_err()
    );
    assert_eq!(
        sql(&mut a, "SELECT note FROM t WHERE id=1").rows,
        vec![vec![Cell::Text("second".into())]]
    );
    assert!(
        a.execute("SET @id=3, @note=unknown_column", &[], false)
            .is_err()
    );
    assert_eq!(
        sql(&mut a, "EXECUTE findrow USING @id").rows,
        vec![vec![Cell::Text("x'); DROP TABLE t; --".into())]]
    );
    assert!(a.execute("EXECUTE addrow USING @id", &[], false).is_err());
    assert!(b.execute("EXECUTE findrow USING @id", &[], false).is_err());
    sql(&mut a, "DEALLOCATE PREPARE findrow");
    assert!(a.execute("EXECUTE findrow USING @id", &[], false).is_err());
}

#[test]
fn sql_prepare_failure_rebinding_and_resource_limits() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    assert!(
        session
            .execute("PREPARE2 bad FROM SELECT 1", &[], false)
            .is_err()
    );
    sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY)");
    sql(&mut session, "INSERT INTO t VALUES(1)");
    sql(&mut session, "PREPARE s FROM 'SELECT id FROM t WHERE id=?'");
    assert!(
        session
            .execute("PREPARE s FROM 'SELECT * FROM missing_table'", &[], false)
            .is_err()
    );
    sql(&mut session, "SET @v=1");
    assert_eq!(
        sql(&mut session, "EXECUTE s USING @v").rows,
        vec![vec![Cell::Int(1)]]
    );
    assert!(
        session
            .execute("PREPARE s FROM 'USE default'", &[], false)
            .is_err()
    );
    assert!(
        session
            .execute("PREPARE s FROM 'DROP DATABASE default'", &[], false)
            .is_err()
    );
    for i in 0..31 {
        sql(
            &mut session,
            &format!("PREPARE p{i} FROM 'SELECT id FROM t'"),
        );
    }
    assert!(
        session
            .execute("PREPARE overflow FROM 'SELECT id FROM t'", &[], false)
            .is_err()
    );
    sql(&mut session, "DEALLOCATE PREPARE p0");
    sql(&mut session, "PREPARE overflow FROM 'SELECT id FROM t'");
}

#[test]
fn direct_prepare_keeps_multiline_and_quoted_source() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE t(id INT PRIMARY KEY, note TEXT)",
    );
    sql(&mut session, "INSERT INTO t VALUES(1,'it''s here')");
    sql(
        &mut session,
        "PREPARE `语句` FROM\n SELECT id FROM t WHERE note = 'it''s here'",
    );
    assert_eq!(
        sql(&mut session, "EXECUTE `语句`").rows,
        vec![vec![Cell::Int(1)]]
    );
}

#[test]
fn account_prepare_binds_values_without_executing_or_reparsing_them() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut session = fixture.session();
    let statement = "CREATE ACCOUNT ? ADMIN_NAME ? IDENTIFIED BY ?";
    assert_eq!(session.execute(statement, &[], true).unwrap().parameters, 3);
    assert!(
        engine
            .internal_account_admin("bound", "admin")
            .unwrap()
            .is_none()
    );
    let values = |name: Cell| {
        vec![
            name,
            Cell::Text("admin".into()),
            Cell::Text("secret".into()),
        ]
    };
    for params in [
        vec![Cell::Text("bound".into())],
        values(Cell::Null),
        values(Cell::Text("bad'); DROP ACCOUNT bound; --".into())),
        vec![
            Cell::Text("bound".into()),
            Cell::Text("admin".into()),
            Cell::Text("".into()),
        ],
        vec![
            Cell::Text("bound".into()),
            Cell::Text("admin".into()),
            Cell::Text("secret".into()),
            Cell::Text("extra".into()),
        ],
    ] {
        assert!(session.execute(statement, &params, false).is_err());
        assert!(
            engine
                .internal_account_admin("bound", "admin")
                .unwrap()
                .is_none()
        );
    }
    session
        .execute(statement, &values(Cell::Text("bound".into())), false)
        .unwrap();
    let tenant = engine
        .internal_account_admin("bound", "admin")
        .unwrap()
        .unwrap()
        .tenant;
    assert!(
        session
            .execute(statement, &values(Cell::Text("bound".into())), false)
            .is_err()
    );
    let mut other = engine.session_for_tenant(tenant).unwrap();
    assert!(other.execute(statement, &[], true).is_err());
    assert!(
        other
            .execute(statement, &values(Cell::Text("illicit".into())), false)
            .is_err()
    );
    assert!(
        other
            .execute(
                "PREPARE s FROM 'CREATE ACCOUNT ? ADMIN_NAME ? IDENTIFIED BY ?'",
                &[],
                false
            )
            .is_err()
    );
    assert!(
        engine
            .internal_account_admin("illicit", "admin")
            .unwrap()
            .is_none()
    );

    sql(
        &mut session,
        "PREPARE s FROM \"CREATE ACCOUNT ? ADMIN_NAME 'admin' IDENTIFIED BY ?\"",
    );
    sql(&mut session, "SET @name='second', @password='secret?'");
    assert!(
        session
            .execute("EXECUTE s USING @name", &[], false)
            .is_err()
    );
    sql(&mut session, "EXECUTE s USING @name, @password");
    assert!(
        engine
            .internal_account_admin("second", "admin")
            .unwrap()
            .is_some()
    );
    assert_eq!(
        session
            .execute(
                "CREATE ACCOUNT quoted ADMIN_NAME '?' IDENTIFIED BY 'secret?'",
                &[],
                true
            )
            .unwrap()
            .parameters,
        0
    );
}
