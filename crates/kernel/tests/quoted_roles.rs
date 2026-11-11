mod common;

use common::{Fixture, sql};
use mors_kernel::engine::Engine;

#[test]
fn quoted_roles_preserve_membership_revocation_and_tenant_boundaries() {
    let mut fixture = Fixture::new();
    let mut sys = fixture.session();
    for statement in [
        "CREATE ROLE ' QuOtEd_R ', 'child_r'",
        "CREATE USER 'CaseUser' IDENTIFIED BY 'synthetic'",
        "GRANT CREATE DATABASE ON ACCOUNT * TO 'QUOTED_R'",
        "GRANT 'QuOtEd_R' TO 'CaseUser'",
        "GRANT 'QuOtEd_R' TO 'child_r'",
        "CREATE ACCOUNT testacct ADMIN_NAME admin IDENTIFIED BY 'synthetic'",
    ] {
        sql(&mut sys, statement);
    }
    assert!(sys.execute("CREATE ROLE quoted_r", &[], false).is_err());
    assert!(
        sys.execute("GRANT 'quoted_r' TO 'caseuser'", &[], false)
            .is_err()
    );
    assert!(
        sys.execute("GRANT 'quoted_r' TO 'CHILD_R'", &[], false)
            .is_err()
    );
    assert!(
        sys.execute("CREATE ROLE 'not_created', 'bad:role'", &[], false)
            .is_err()
    );
    assert!(sys.execute("DROP ROLE not_created", &[], false).is_err());
    for role in ["'bad role'", "'bad#role'", "'PUBLIC'"] {
        assert!(
            sys.execute(&format!("CREATE ROLE {role}"), &[], false)
                .is_err()
        );
    }
    let engine = fixture.engine.as_ref().unwrap();
    let identity = engine
        .internal_account_user("sys", "CaseUser", Some("quoted_r"))
        .unwrap()
        .unwrap()
        .session;
    assert!(
        engine
            .internal_account_user("sys", "caseuser", Some("quoted_r"))
            .unwrap()
            .is_none()
    );
    let tenant = engine
        .internal_account_admin("testacct", "admin")
        .unwrap()
        .unwrap()
        .tenant;
    let mut other = engine.session_for_tenant(tenant).unwrap();
    sql(&mut other, "CREATE ROLE 'quoted_r'");
    assert!(
        engine
            .internal_account_user("testacct", "CaseUser", Some("quoted_r"))
            .unwrap()
            .is_none()
    );
    let mut user = engine.session_for_user(identity).unwrap();
    sql(&mut user, "CREATE DATABASE first_quote");
    sql(&mut user, "SET ROLE public");
    assert!(user.execute("CREATE DATABASE denied", &[], false).is_err());
    sql(&mut user, "SET ROLE 'QUOTED_R'");
    sql(&mut user, "CREATE DATABASE second_quote");
    sql(
        &mut sys,
        "REVOKE CREATE DATABASE ON ACCOUNT * FROM 'Quoted_R'",
    );
    assert!(user.execute("CREATE DATABASE revoked", &[], false).is_err());
    sql(&mut sys, "REVOKE 'QUOTED_R' FROM 'CaseUser'");
    assert!(user.execute("SET ROLE 'quoted_r'", &[], false).is_err());
    sql(&mut sys, "ALTER ROLE 'QuOtEd_R' RENAME TO 'RENAMED_R'");
    sql(&mut sys, "DROP ROLE 'RENAMED_R', 'child_r'");
    drop((sys, user, other));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    assert!(
        engine
            .internal_account_user("sys", "CaseUser", Some("quoted_r"))
            .unwrap()
            .is_none()
    );
    let mut other = engine.session_for_tenant(tenant).unwrap();
    sql(&mut other, "DROP ROLE 'QuOtEd_R'");
}
