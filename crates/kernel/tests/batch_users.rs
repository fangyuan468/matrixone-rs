mod common;

use common::{Fixture, sql};
use mors_kernel::engine::Engine;

#[test]
fn user_batches_share_the_default_role_and_commit_atomically() {
    let mut fixture = Fixture::new();
    let mut sys = fixture.session();
    sql(&mut sys, "CREATE ROLE r,s");
    sql(&mut sys, "GRANT CREATE DATABASE ON ACCOUNT * TO r");
    sql(
        &mut sys,
        "CREATE USER a IDENTIFIED BY 'a', b IDENTIFIED BY 'b' DEFAULT ROLE r",
    );
    let engine = fixture.engine.as_ref().unwrap();
    let identities = ["a", "b"].map(|name| {
        engine
            .internal_account_user("sys", name, None)
            .unwrap()
            .unwrap()
            .session
    });
    assert_ne!(
        engine
            .internal_account_user("sys", "a", None)
            .unwrap()
            .unwrap()
            .verifier,
        engine
            .internal_account_user("sys", "b", None)
            .unwrap()
            .unwrap()
            .verifier,
    );
    let mut user = engine.session_for_user(identities[0].clone()).unwrap();
    sql(&mut user, "CREATE DATABASE owned");
    sql(&mut sys, "GRANT s TO a");

    for statement in [
        "CREATE USER c IDENTIFIED BY 'x', a IDENTIFIED BY 'x'",
        "CREATE USER c IDENTIFIED BY 'x', c IDENTIFIED BY 'x'",
        "CREATE USER c IDENTIFIED BY 'x', r IDENTIFIED BY 'x'",
        "CREATE USER c IDENTIFIED BY 'x', d IDENTIFIED BY 'x' DEFAULT ROLE missing",
    ] {
        assert_eq!(
            sys.execute(statement, &[], false).unwrap_err().code,
            20101,
            "{statement}"
        );
        assert!(
            engine
                .internal_account_user("sys", "c", None)
                .unwrap()
                .is_none()
        );
    }
    assert_eq!(
        sys.execute(
            "CREATE USER IF NOT EXISTS a IDENTIFIED BY 'x' DEFAULT ROLE missing",
            &[],
            false
        )
        .unwrap_err()
        .code,
        20101
    );
    sql(
        &mut sys,
        "CREATE USER IF NOT EXISTS r IDENTIFIED BY 'x', a IDENTIFIED BY 'x', c IDENTIFIED BY 'c' DEFAULT ROLE r",
    );
    assert!(
        engine
            .internal_account_user("sys", "c", Some("r"))
            .unwrap()
            .is_some()
    );

    for statement in ["DROP USER a,missing", "DROP USER a,a"] {
        assert_eq!(
            sys.execute(statement, &[], false).unwrap_err().code,
            20101,
            "{statement}"
        );
        assert!(engine.session_for_user(identities[0].clone()).is_ok());
        assert!(
            engine
                .internal_account_user("sys", "a", Some("s"))
                .unwrap()
                .is_some()
        );
    }
    sql(&mut sys, "DROP USER a,b,c");
    assert!(engine.session_for_user(identities[0].clone()).is_err());
    sql(&mut sys, "CREATE USER a IDENTIFIED BY 'new'");
    assert!(engine.session_for_user(identities[0].clone()).is_err());
    assert!(engine.internal_account_user("sys", "a", Some("s")).is_err());
    sql(&mut sys, "DROP USER IF EXISTS a,missing,a");
    drop((sys, user));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
}
