mod common;

use common::{Fixture, sql};

#[test]
fn rejected_user_ddl_preserves_credentials_and_enforces_privileges() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = fixture.session();
    sql(
        &mut admin,
        "CREATE USER alice IDENTIFIED BY 'old-a', bob IDENTIFIED BY 'old-b'",
    );
    let alice = engine
        .internal_account_user("sys", "alice", None)
        .unwrap()
        .unwrap();
    let bob = engine
        .internal_account_user("sys", "bob", None)
        .unwrap()
        .unwrap();
    let alice_verifier = alice.verifier;
    let bob_verifier = bob.verifier;
    let mut actor = engine.session_for_user(alice.session).unwrap();
    let batch = "ALTER USER alice IDENTIFIED BY 'new-a', bob IDENTIFIED BY 'new-b'";
    let error = actor.execute(batch, &[], false).err().unwrap();
    assert_eq!(
        error.message,
        "internal error: do not have privilege to execute the statement"
    );
    let error = admin.execute(batch, &[], false).err().unwrap();
    assert_eq!(
        error.message,
        "internal error: can only alter one user at a time"
    );
    assert_eq!(
        engine
            .internal_account_user("sys", "alice", None)
            .unwrap()
            .unwrap()
            .verifier,
        alice_verifier
    );
    assert_eq!(
        engine
            .internal_account_user("sys", "bob", None)
            .unwrap()
            .unwrap()
            .verifier,
        bob_verifier
    );
    sql(
        &mut admin,
        "ALTER USER alice IDENTIFIED BY 'password,with,commas'",
    );
    assert_ne!(
        engine
            .internal_account_user("sys", "alice", None)
            .unwrap()
            .unwrap()
            .verifier,
        alice_verifier
    );
    let error = admin
        .execute(
            "CREATE USER rejected1 IDENTIFIED BY 'x', rejected2 IDENTIFIED BY 'x' DEFAULT ROLE moadmin",
            &[],
            false,
        )
        .err()
        .unwrap();
    assert_eq!(
        error.message,
        "internal error: the role moadmin can not be granted to non administration user rejected1"
    );
    assert!(
        engine
            .internal_account_user("sys", "rejected1", None)
            .unwrap()
            .is_none()
    );
    assert!(
        engine
            .internal_account_user("sys", "rejected2", None)
            .unwrap()
            .is_none()
    );
}

#[test]
fn leading_comments_preserve_user_role_and_grant_dispatch() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = fixture.session();
    for statement in [
        "/* cloud_nonuser */ CREATE ROLE app_role",
        "/* cloud_nonuser */ CREATE USER app_user IDENTIFIED BY 'synthetic' DEFAULT ROLE app_role",
        "/* cloud_nonuser */ GRANT CREATE DATABASE ON ACCOUNT * TO app_role",
    ] {
        sql(&mut admin, statement);
    }
    let identity = engine
        .internal_account_user("sys", "app_user", None)
        .unwrap()
        .unwrap()
        .session;
    assert_eq!(identity.role, "app_role");
    let mut user = engine.session_for_user(identity).unwrap();
    sql(&mut user, "CREATE DATABASE comment_visible");
    assert!(
        user.execute("/* cloud_nonuser */ CREATE ROLE denied", &[], false)
            .is_err()
    );
    assert!(
        admin
            .execute(
                "CREATE /* hidden */ USER hidden IDENTIFIED BY 'synthetic'",
                &[],
                false
            )
            .is_err()
    );
    assert!(
        engine
            .internal_account_user("sys", "hidden", None)
            .unwrap()
            .is_none()
    );
}

#[test]
fn ordinary_suffix_comments_preserve_single_role_statement() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = fixture.session();
    for statement in [
        "CREATE ROLE suffix_role # comment",
        "CREATE ROLE suffix_extra; -- comment",
        "CREATE USER suffix_user IDENTIFIED BY 'synthetic-fixture' DEFAULT ROLE suffix_role; -- comment",
        "GRANT suffix_extra TO suffix_user /* comment */;",
        "ALTER USER suffix_user IDENTIFIED BY 'synthetic-next'; /* comment */",
    ] {
        assert!(
            admin.execute(statement, &[], false).is_ok(),
            "ordinary suffix comment rejected"
        );
    }
    let identity = engine
        .internal_account_user("sys", "suffix_user", None)
        .unwrap()
        .unwrap()
        .session;
    assert_eq!(identity.role, "suffix_role");
    let mut restricted = engine.session_for_user(identity).unwrap();
    sql(&mut restricted, "SET ROLE suffix_extra");
    let error = restricted
        .execute("CREATE ROLE denied_suffix; -- comment", &[], false)
        .err()
        .unwrap();
    assert_eq!(error.code, 20101);

    for statement in [
        "CREATE ROLE rejected_suffix; /*! SELECT 217 */",
        "CREATE ROLE rejected_suffix; -- separator\nCREATE ROLE rejected_second",
    ] {
        assert!(admin.execute(statement, &[], false).is_err());
    }
    assert!(sql(&mut admin, "SELECT role_name FROM mo_catalog.mo_role WHERE role_name IN ('denied_suffix','rejected_suffix','rejected_second')").rows.is_empty());
}
