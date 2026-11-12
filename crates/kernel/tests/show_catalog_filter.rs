mod common;

use common::{Fixture, sql};
use mors_kernel::engine::Cell;

#[test]
fn show_filters_and_explicit_database_use_the_transaction_view() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE DATABASE alpha",
        "CREATE DATABASE beta",
        "CREATE TABLE alpha.t_one (a INT)",
        "CREATE TABLE alpha.t_two (a INT)",
        "CREATE VIEW alpha.v_one AS SELECT a FROM alpha.t_one",
        "USE beta",
    ] {
        sql(&mut session, statement);
    }
    assert_eq!(
        sql(&mut session, "SHOW DATABASES LIKE 'alp%'").rows,
        vec![vec![Cell::Text("alpha".into())]]
    );
    assert_eq!(
        sql(&mut session, "SHOW DATABASES WHERE `Database` = 'alpha'").rows,
        vec![vec![Cell::Text("alpha".into())]]
    );
    let tables = sql(&mut session, "SHOW TABLES FROM alpha LIKE 't_%'");
    assert_eq!(tables.columns[0].name, "Tables_in_alpha");
    assert_eq!(
        tables.rows,
        vec![
            vec![Cell::Text("t_one".into())],
            vec![Cell::Text("t_two".into())]
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SHOW TABLES IN alpha WHERE `Tables_in_alpha` = 'v_one'"
        )
        .rows,
        vec![vec![Cell::Text("v_one".into())]]
    );
    assert!(sql(&mut session, "SHOW TABLES").rows.is_empty());
    let prepared = session
        .execute("SHOW TABLES FROM alpha LIKE 't_%'", &[], true)
        .unwrap();
    assert_eq!(prepared.columns[0].name, "Tables_in_alpha");
    assert!(prepared.rows.is_empty());
    assert_eq!(
        session
            .execute("SHOW TABLES FROM missing", &[], false)
            .unwrap_err()
            .code,
        1049
    );
    assert!(
        session
            .execute("SHOW TABLES FROM beta WHERE missing = 'x'", &[], true)
            .is_err()
    );
    for statement in [
        "SHOW GLOBAL DATABASES",
        "SHOW FULL DATABASES",
        "SHOW FULL TABLES FROM alpha",
        "SHOW TABLES FROM alpha LIKE 't%' LIMIT 1",
        "SHOW TABLES FROM alpha WHERE `Tables_in_alpha` = ?",
        "SHOW TABLES FROM alpha; DROP DATABASE alpha",
        "SHOW /*!50000 FULL */ TABLES FROM alpha",
    ] {
        assert!(
            session.execute(statement, &[], true).is_err(),
            "{statement}"
        );
    }
    sql(&mut session, "BEGIN");
    sql(&mut session, "CREATE TABLE alpha.t_uncommitted (a INT)");
    assert_eq!(
        sql(&mut session, "SHOW TABLES FROM alpha LIKE 't_uncommitted'")
            .rows
            .len(),
        1
    );
    sql(&mut session, "ROLLBACK");
    assert!(
        sql(&mut session, "SHOW TABLES FROM alpha LIKE 't_uncommitted'")
            .rows
            .is_empty()
    );
}

#[test]
fn show_explicit_database_checks_that_database_and_tenant() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE DATABASE alpha",
        "CREATE DATABASE beta",
        "CREATE TABLE alpha.t (a INT)",
        "CREATE TABLE beta.u (a INT)",
        "CREATE ROLE reader",
        "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE reader",
        "GRANT SHOW TABLES ON DATABASE alpha TO reader",
    ] {
        sql(&mut admin, statement);
    }
    let identity = engine
        .internal_account_user("sys", "u", None)
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(identity).unwrap();
    assert_eq!(
        sql(&mut user, "SHOW TABLES FROM alpha LIKE 't%'").rows,
        vec![vec![Cell::Text("t".into())]]
    );
    assert!(user.execute("SHOW TABLES FROM beta", &[], false).is_err());
    sql(
        &mut admin,
        "REVOKE SHOW TABLES ON DATABASE alpha FROM reader",
    );
    assert!(user.execute("SHOW TABLES FROM alpha", &[], false).is_err());
    assert!(user.execute("SHOW TABLES FROM alpha", &[], true).is_err());

    engine.create_tenant_namespace(1).unwrap();
    let mut tenant = engine.session_for_tenant(1).unwrap();
    sql(&mut tenant, "CREATE DATABASE alpha");
    sql(&mut tenant, "CREATE TABLE alpha.private_t (a INT)");
    assert_eq!(
        sql(&mut tenant, "SHOW TABLES FROM alpha").rows,
        vec![vec![Cell::Text("private_t".into())]]
    );
    assert_eq!(
        sql(&mut admin, "SHOW TABLES FROM alpha").rows,
        vec![vec![Cell::Text("t".into())]]
    );
}
