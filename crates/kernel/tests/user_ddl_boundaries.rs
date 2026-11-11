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
