mod common;

use common::{Fixture, sql};

#[test]
fn switch_role_requires_current_direct_grant_and_is_session_scoped() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = fixture.session();
    for statement in [
        "CREATE ROLE r1,r2,r3",
        "CREATE USER u IDENTIFIED BY 'synthetic'",
        "GRANT r1,r2 TO u",
        "GRANT r3 TO r1",
        "GRANT CREATE DATABASE ON ACCOUNT * TO r2",
    ] {
        sql(&mut admin, statement);
    }
    let identity = engine
        .internal_account_user("sys", "u", None)
        .unwrap()
        .unwrap()
        .session;
    let mut first = engine.session_for_user(identity.clone()).unwrap();
    let mut second = engine.session_for_user(identity).unwrap();
    assert!(first.execute("CREATE DATABASE before", &[], false).is_err());
    sql(&mut first, "SET ROLE r2");
    sql(&mut first, "CREATE DATABASE permitted");
    assert!(
        second
            .execute("CREATE DATABASE isolated", &[], false)
            .is_err()
    );
    assert_eq!(
        first.execute("SET ROLE r3", &[], false).unwrap_err().code,
        20101
    );
    assert_eq!(
        first
            .execute("SET ROLE missing", &[], false)
            .unwrap_err()
            .code,
        20101
    );
    sql(&mut first, "CREATE DATABASE failed_switch_preserves_role");
    assert!(first.execute("SET ROLE r1", &[], true).is_err());
    sql(&mut first, "BEGIN");
    assert!(first.execute("SET ROLE r1", &[], false).is_err());
    sql(&mut first, "ROLLBACK");
    sql(&mut admin, "REVOKE r2 FROM u");
    assert!(
        first
            .execute("CREATE DATABASE revoked", &[], false)
            .is_err()
    );
    assert!(first.execute("SET ROLE r2", &[], false).is_err());
    sql(&mut first, "SET ROLE r1");
    assert!(
        first
            .execute("CREATE DATABASE r1_denied", &[], false)
            .is_err()
    );
    sql(&mut first, "SET ROLE public");
    assert!(
        first
            .execute("CREATE DATABASE public_denied", &[], false)
            .is_err()
    );
    assert!(admin.execute("SET ROLE public", &[], false).is_err());
    sql(&mut admin, "DROP USER u");
    assert!(first.execute("SET ROLE public", &[], false).is_err());
}
