mod common;

use common::{Fixture, sql};

#[test]
fn if_exists_skips_missing_targets_without_retaining_existing_grants() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    engine.initialize_bootstrap("root", [7; 20]).unwrap();
    let mut admin = fixture.session();
    for statement in [
        "CREATE ROLE r,other,base",
        "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
        "CREATE USER v IDENTIFIED BY 'synthetic' DEFAULT ROLE other",
        "CREATE DATABASE d",
        "CREATE TABLE d.t (a INT)",
        "INSERT INTO d.t VALUES (1)",
        "GRANT SELECT ON TABLE d.t TO r,other",
    ] {
        sql(&mut admin, statement);
    }
    let session = |name| {
        let identity = engine
            .internal_account_user("sys", name, None)
            .unwrap()
            .unwrap()
            .session;
        engine.session_for_user(identity).unwrap()
    };
    let mut user = session("u");
    let mut other = session("v");
    assert!(
        admin
            .execute("REVOKE SELECT ON TABLE d.t FROM r,missing", &[], false)
            .is_err()
    );
    sql(&mut user, "SELECT * FROM d.t");
    sql(
        &mut admin,
        "REVOKE IF EXISTS SELECT ON TABLE d.t FROM missing,r",
    );
    assert!(user.execute("SELECT * FROM d.t", &[], false).is_err());
    sql(&mut other, "SELECT * FROM d.t");
    for statement in [
        "REVOKE IF EXISTS SELECT ON TABLE d.missing FROM r,missing",
        "REVOKE IF EXISTS SELECT ON TABLE missing.* FROM r,missing",
        "REVOKE IF EXISTS SELECT ON TABLE d.t FROM r,moadmin",
    ] {
        assert!(admin.execute(statement, &[], false).is_err(), "{statement}");
    }
    sql(&mut admin, "GRANT SELECT,INSERT ON TABLE d.t TO r");
    assert!(
        admin
            .execute(
                "REVOKE IF EXISTS SELECT ON TABLE d.t FROM r,moadmin",
                &[],
                false
            )
            .is_err()
    );
    sql(&mut user, "SELECT * FROM d.t");
    sql(
        &mut admin,
        "REVOKE IF EXISTS SELECT,INSERT ON TABLE d.t FROM r,missing",
    );
    assert!(user.execute("SELECT * FROM d.t", &[], false).is_err());
    assert!(
        user.execute("INSERT INTO d.t VALUES (2)", &[], false)
            .is_err()
    );

    sql(&mut admin, "GRANT CREATE TABLE ON DATABASE d TO r,other");
    sql(
        &mut admin,
        "REVOKE IF EXISTS CREATE TABLE ON DATABASE d FROM r,missing",
    );
    assert!(
        user.execute("CREATE TABLE d.denied (a INT)", &[], false)
            .is_err()
    );
    sql(&mut other, "CREATE TABLE d.allowed (a INT)");
    sql(&mut admin, "GRANT SHOW DATABASES ON ACCOUNT * TO r");
    sql(
        &mut admin,
        "REVOKE IF EXISTS SHOW DATABASES ON ACCOUNT * FROM missing,r",
    );
    assert!(user.execute("SHOW DATABASES", &[], false).is_err());

    sql(&mut admin, "GRANT CREATE DATABASE ON ACCOUNT * TO r,other");
    assert!(
        admin
            .execute(
                "REVOKE CREATE DATABASE ON ACCOUNT * FROM r,missing",
                &[],
                false
            )
            .is_err()
    );
    sql(&mut user, "CREATE DATABASE retained");
    sql(
        &mut admin,
        "REVOKE IF EXISTS CREATE DATABASE ON ACCOUNT * FROM missing,r",
    );
    assert!(user.execute("CREATE DATABASE revoked", &[], false).is_err());
    sql(&mut other, "CREATE DATABASE still_allowed");

    sql(&mut admin, "GRANT SELECT ON TABLE d.t TO base");
    sql(&mut admin, "GRANT base TO r");
    sql(&mut user, "SELECT * FROM d.t");
    for statement in [
        "REVOKE IF EXISTS missing FROM r",
        "REVOKE IF EXISTS base FROM r,moadmin",
        "REVOKE IF EXISTS base FROM r,root",
    ] {
        assert!(admin.execute(statement, &[], false).is_err(), "{statement}");
        sql(&mut user, "SELECT * FROM d.t");
    }
    sql(&mut admin, "REVOKE IF EXISTS base FROM missing,r");
    assert!(user.execute("SELECT * FROM d.t", &[], false).is_err());
    sql(&mut admin, "GRANT base TO u");
    sql(&mut user, "SET ROLE base");
    sql(&mut user, "SET ROLE r");
    sql(&mut admin, "REVOKE IF EXISTS base FROM missing,u");
    assert!(user.execute("SET ROLE base", &[], false).is_err());
}
