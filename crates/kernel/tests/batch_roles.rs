mod common;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};

#[test]
fn role_batches_are_atomic_and_keep_ownership_and_identity_consistent() {
    let mut fixture = Fixture::new();
    let mut sys = fixture.session();
    sql(&mut sys, "CREATE ROLE a,b");
    sql(&mut sys, "CREATE ROLE IF NOT EXISTS a,b,public,a");
    sql(
        &mut sys,
        "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE a",
    );
    sql(&mut sys, "GRANT CREATE DATABASE ON ACCOUNT * TO a");
    let engine = fixture.engine.as_ref().unwrap();
    let identity = engine
        .internal_account_user("sys", "u", None)
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(identity.clone()).unwrap();
    sql(&mut user, "CREATE DATABASE owned");
    sql(&mut user, "CREATE TABLE owned.t(id INT)");
    sql(&mut user, "INSERT INTO owned.t VALUES (42)");

    for statement in [
        "CREATE ROLE c,a",
        "CREATE ROLE c,c",
        "CREATE ROLE c,u",
        "CREATE ROLE c,public",
    ] {
        assert_eq!(
            sys.execute(statement, &[], false).unwrap_err().code,
            20101,
            "{statement}"
        );
        sql(&mut sys, "CREATE ROLE c");
        sql(&mut sys, "DROP ROLE c");
    }
    assert_eq!(
        sys.execute(
            "CREATE USER b IDENTIFIED BY 'synthetic' DEFAULT ROLE a",
            &[],
            false
        )
        .unwrap_err()
        .code,
        20101
    );
    for statement in ["DROP ROLE a,missing", "DROP ROLE a,a", "DROP ROLE a,public"] {
        assert_eq!(
            sys.execute(statement, &[], false).unwrap_err().code,
            20101,
            "{statement}"
        );
        assert_eq!(
            sql(&mut user, "SELECT id FROM owned.t").rows,
            vec![vec![Cell::Int(42)]]
        );
        assert_eq!(
            sys.execute("CREATE ROLE b", &[], false).unwrap_err().code,
            20101
        );
    }
    sql(&mut sys, "DROP ROLE IF EXISTS b,missing,b");
    sql(&mut sys, "CREATE ROLE b");
    sql(&mut sys, "DROP ROLE a,b");
    assert!(engine.session_for_user(identity.clone()).is_err());
    sql(&mut sys, "CREATE ROLE a,b");
    assert!(engine.session_for_user(identity).is_err());
    drop((sys, user));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
}
