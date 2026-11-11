mod common;

use common::{Fixture, sql};

#[test]
fn mixed_grants_are_atomic_and_change_real_account_operations() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = fixture.session();
    for statement in [
        "CREATE ROLE worker,recipient",
        "CREATE USER actor IDENTIFIED BY 'synthetic' DEFAULT ROLE worker",
        "CREATE USER victim IDENTIFIED BY 'synthetic'",
    ] {
        sql(&mut admin, statement);
    }
    let identity = engine
        .internal_account_user("sys", "actor", None)
        .unwrap()
        .unwrap()
        .session;
    let mut actor = engine.session_for_user(identity).unwrap();
    let create = "CREATE USER candidate IDENTIFIED BY 'synthetic'";
    for grant in [
        "GRANT CONNECT,CREATE USER,DROP USER ON ACCOUNT * TO worker,missing",
        "GRANT CREATE USER,CREATE ACCOUNT ON ACCOUNT * TO worker",
        "GRANT CONNECT,CREATE USER ON DATABASE * TO worker",
        "GRANT CREATE USER,DROP USER ON ACCOUNT * TO worker WITH GRANT OPTION",
    ] {
        assert!(admin.execute(grant, &[], false).is_err(), "{grant}");
        assert!(actor.execute(create, &[], false).is_err(), "{grant}");
    }
    sql(
        &mut admin,
        "GRANT CONNECT,CREATE USER,DROP USER ON ACCOUNT * TO worker",
    );
    sql(&mut actor, create);
    sql(&mut actor, "DROP USER candidate");
    assert!(
        actor
            .execute("ALTER USER victim IDENTIFIED BY 'new'", &[], false)
            .is_err()
    );
    sql(
        &mut admin,
        "GRANT CONNECT,CREATE USER,ALTER USER,DROP USER ON ACCOUNT * TO worker",
    );
    sql(&mut actor, "ALTER USER victim IDENTIFIED BY 'new'");
    assert!(
        admin
            .execute(
                "REVOKE CREATE USER,DROP USER ON ACCOUNT * FROM worker,missing",
                &[],
                false
            )
            .is_err()
    );
    sql(&mut actor, create);
    sql(&mut actor, "DROP USER candidate");
    assert!(
        admin
            .execute(
                "REVOKE CONNECT,CREATE USER ON ACCOUNT * FROM worker,public",
                &[],
                false
            )
            .is_err()
    );
    sql(&mut actor, create);
    sql(
        &mut admin,
        "REVOKE IF EXISTS CREATE USER,DROP USER ON ACCOUNT * FROM worker,missing",
    );
    assert!(
        actor
            .execute("CREATE USER removed IDENTIFIED BY 'synthetic'", &[], false)
            .is_err()
    );
    assert!(actor.execute("DROP USER candidate", &[], false).is_err());
    sql(&mut actor, "ALTER USER victim IDENTIFIED BY 'synthetic'");
    sql(
        &mut admin,
        "GRANT CREATE USER,DROP USER ON ACCOUNT * TO recipient",
    );
    sql(&mut admin, "GRANT recipient TO worker");
    sql(
        &mut actor,
        "CREATE USER inherited IDENTIFIED BY 'synthetic'",
    );
    sql(&mut actor, "DROP USER inherited");
    sql(&mut admin, "REVOKE recipient FROM worker");
    assert!(
        actor
            .execute("CREATE USER denied IDENTIFIED BY 'synthetic'", &[], false)
            .is_err()
    );
}

#[test]
fn mixed_grants_require_delegation_and_do_not_cross_tenants() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut system = fixture.session();
    for tenant in ["a", "b"] {
        sql(
            &mut system,
            &format!("CREATE ACCOUNT {tenant} ADMIN_NAME admin IDENTIFIED BY 'synthetic'"),
        );
        let id = engine
            .internal_account_admin(tenant, "admin")
            .unwrap()
            .unwrap()
            .tenant;
        let mut admin = engine.session_for_tenant(id).unwrap();
        sql(&mut admin, "CREATE ROLE worker,recipient");
        sql(
            &mut admin,
            "CREATE USER actor IDENTIFIED BY 'synthetic' DEFAULT ROLE worker",
        );
        if tenant == "a" {
            sql(
                &mut admin,
                "GRANT ALL ON ACCOUNT * TO worker WITH GRANT OPTION",
            );
        }
    }
    for tenant in ["a", "b"] {
        let identity = engine
            .internal_account_user(tenant, "actor", None)
            .unwrap()
            .unwrap()
            .session;
        let mut actor = engine.session_for_user(identity).unwrap();
        let grant = "GRANT CONNECT,CREATE USER,DROP USER ON ACCOUNT * TO recipient";
        assert_eq!(actor.execute(grant, &[], false).is_ok(), tenant == "a");
        assert!(
            actor
                .execute(
                    "REVOKE CREATE USER,DROP USER ON ACCOUNT * FROM recipient",
                    &[],
                    false
                )
                .is_err()
        );
    }
}
