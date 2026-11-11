mod common;

use common::{Fixture, sql};
use mors_kernel::engine::Cell;

#[test]
fn current_role_uses_the_session_and_rejects_unsupported_frozen_prepares() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = fixture.session();
    let role = |name: &str| vec![vec![Cell::Text(name.to_owned())]];
    assert_eq!(
        sql(&mut admin, "SELECT current_role()").rows,
        role("moadmin")
    );
    engine.create_tenant_namespace(7).unwrap();
    let mut tenant_admin = engine.session_for_tenant(7).unwrap();
    assert_eq!(
        sql(&mut tenant_admin, "SELECT current_role()").rows,
        role("accountadmin")
    );
    for statement in [
        "CREATE ROLE r1,r2",
        "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r1",
        "GRANT r2 TO u",
        "CREATE TABLE t(id INT)",
        "INSERT INTO t VALUES(1)",
        "CREATE VIEW v AS SELECT current_role() AS who FROM t",
        "CREATE VIEW v2 AS SELECT who FROM v",
        "GRANT SELECT ON VIEW default.v TO r1,r2",
        "GRANT SELECT ON VIEW default.v2 TO r1,r2",
    ] {
        sql(&mut admin, statement);
    }
    let identity = engine
        .internal_account_user("sys", "u", None)
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(identity).unwrap();
    let result = sql(&mut user, "SELECT current_role()");
    assert_eq!(result.columns[0].kind, "varchar");
    assert_eq!(result.rows, role("r1"));
    assert_eq!(sql(&mut user, "SELECT who FROM v").rows, role("r1"));
    assert_eq!(sql(&mut user, "SELECT who FROM v2").rows, role("r1"));
    sql(&mut user, "PREPARE live FROM 'SELECT current_role_name()'");
    assert_eq!(sql(&mut user, "EXECUTE live").rows, role("r1"));
    assert_eq!(
        user.execute("SELECT current_role(1)", &[], false)
            .unwrap_err()
            .code,
        1064
    );
    assert!(user.execute("SELECT current_role()", &[], true).is_err());
    assert!(
        user.execute("PREPARE frozen FROM 'SELECT current_role()'", &[], false)
            .is_err()
    );
    for view in ["v", "v2"] {
        let error = user
            .execute(&format!("SELECT who FROM {view}"), &[], true)
            .unwrap_err();
        assert_eq!(error.code, 1235);
    }
    user.execute("SELECT 'current_role()'", &[], true).unwrap();
    sql(&mut user, "SET ROLE r2");
    assert_eq!(sql(&mut user, "SELECT current_role()").rows, role("r2"));
    assert_eq!(sql(&mut user, "SELECT who FROM v").rows, role("r2"));
    assert_eq!(sql(&mut user, "SELECT who FROM v2").rows, role("r2"));
    assert_eq!(sql(&mut user, "EXECUTE live").rows, role("r2"));
    sql(&mut user, "SET @who=current_role_name()");
    sql(&mut user, "PREPARE echo FROM 'SELECT ?'");
    assert_eq!(sql(&mut user, "EXECUTE echo USING @who").rows, role("r2"));
    sql(&mut admin, "REVOKE r2 FROM u");
    assert!(user.execute("SELECT current_role()", &[], false).is_err());
}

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

#[test]
fn secondary_roles_choose_primary_and_recheck_membership_on_each_operation() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE ROLE earlier",
        "CREATE ROLE later,inherited",
        "CREATE USER u IDENTIFIED BY 'synthetic'",
        "GRANT later,earlier TO u",
        "GRANT inherited TO later",
        "GRANT CREATE DATABASE ON ACCOUNT * TO inherited",
        "GRANT CREATE DATABASE ON ACCOUNT * TO earlier",
    ] {
        sql(&mut admin, statement);
    }
    let identity = engine
        .internal_account_user("sys", "u", None)
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(identity.clone()).unwrap();
    let mut other_session = engine.session_for_user(identity).unwrap();
    sql(&mut user, "SET ROLE earlier");
    sql(&mut user, "CREATE DATABASE owned");
    sql(
        &mut admin,
        "REVOKE CREATE DATABASE ON ACCOUNT * FROM earlier",
    );
    sql(&mut admin, "GRANT CREATE TABLE ON DATABASE owned TO later");
    sql(&mut user, "SET ROLE later");
    sql(&mut user, "CREATE TABLE owned.before_all (a INT)");
    sql(&mut user, "SET SECONDARY ROLE ALL");
    sql(&mut user, "CREATE TABLE owned.during_all (a INT)");
    sql(&mut user, "INSERT INTO owned.during_all VALUES (1)");
    sql(&mut user, "CREATE DATABASE inherited_create");
    sql(&mut user, "SET ROLE later");
    sql(&mut user, "CREATE DATABASE secondary_owned");
    sql(&mut user, "SET SECONDARY ROLE ALL");
    sql(&mut user, "USE secondary_owned");
    sql(&mut user, "DROP DATABASE secondary_owned");
    assert!(
        other_session
            .execute("CREATE DATABASE session_isolation", &[], false)
            .is_err()
    );
    sql(&mut admin, "REVOKE later FROM u");
    assert!(user.execute("CREATE DATABASE revoked", &[], false).is_err());
    sql(&mut admin, "GRANT later TO u");
    sql(&mut user, "CREATE DATABASE restored");
    sql(&mut user, "SET ROLE earlier");
    assert!(
        user.execute("CREATE DATABASE switch_resets_secondary", &[], false)
            .is_err()
    );
    sql(&mut user, "SET SECONDARY ROLE ALL");
    sql(&mut user, "CREATE DATABASE all_reenabled");
    sql(&mut user, "SET SECONDARY ROLE NONE");
    assert!(
        user.execute("CREATE DATABASE no_secondary", &[], false)
            .is_err()
    );
    assert_eq!(
        sql(&mut user, "SELECT * FROM owned.during_all").rows.len(),
        1
    );
    sql(&mut user, "SET ROLE later");
    assert!(
        user.execute("DROP TABLE owned.during_all", &[], false)
            .is_err()
    );
    sql(&mut user, "DROP TABLE owned.before_all");
    sql(&mut user, "SET ROLE earlier");
    sql(&mut user, "DROP TABLE owned.during_all");
    sql(&mut user, "DROP DATABASE owned");
    assert!(
        user.execute("CREATE DATABASE switch_disabled_all", &[], false)
            .is_err()
    );
    assert!(user.execute("SET SECONDARY ROLE ALL", &[], true).is_err());
    sql(&mut user, "BEGIN");
    assert!(user.execute("SET SECONDARY ROLE ALL", &[], false).is_err());
    sql(&mut user, "ROLLBACK");
    assert!(admin.execute("SET SECONDARY ROLE ALL", &[], false).is_err());
    sql(&mut admin, "DROP USER u");
    assert!(user.execute("SET SECONDARY ROLE ALL", &[], false).is_err());
}
