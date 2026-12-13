use crate::common::{Fixture, sql};
use mors_kernel::engine::Engine;

#[test]
fn locks_survive_restart_and_are_removed_with_user_and_tenant() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    engine.initialize_bootstrap("root", [7; 20]).unwrap();
    let mut sys = engine.session();
    for name in ["a", "b"] {
        sql(
            &mut sys,
            &format!("CREATE ACCOUNT {name} ADMIN_NAME admin IDENTIFIED BY 'synthetic'"),
        );
        let tenant = engine
            .internal_account_admin(name, "admin")
            .unwrap()
            .unwrap()
            .tenant;
        let mut admin = engine.session_for_tenant(tenant).unwrap();
        sql(&mut admin, "CREATE USER u IDENTIFIED BY 'synthetic'");
        if name == "a" {
            sql(&mut admin, "ALTER USER u LOCK");
            sql(&mut admin, "ALTER USER admin LOCK");
        }
    }
    sql(&mut sys, "ALTER USER root LOCK");
    drop(sys);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    assert!(engine.bootstrap_verifier().is_err());
    assert!(engine.internal_account_admin("a", "admin").is_err());
    assert!(engine.internal_account_user("a", "u", None).is_err());
    assert!(
        engine
            .internal_account_admin("b", "admin")
            .unwrap()
            .is_some()
    );
    assert!(
        engine
            .internal_account_user("b", "u", None)
            .unwrap()
            .is_some()
    );
    let mut admin = engine.session_for_tenant(1).unwrap();
    sql(&mut admin, "DROP USER u");
    sql(&mut admin, "CREATE USER u IDENTIFIED BY 'synthetic'");
    assert!(
        engine
            .internal_account_user("a", "u", None)
            .unwrap()
            .is_some()
    );
    let mut sys = engine.session();
    sql(&mut sys, "DROP ACCOUNT a");
    sql(
        &mut sys,
        "CREATE ACCOUNT a ADMIN_NAME admin IDENTIFIED BY 'synthetic'",
    );
    assert!(
        engine
            .internal_account_admin("a", "admin")
            .unwrap()
            .is_some()
    );
    sql(&mut sys, "ALTER USER root UNLOCK");
    assert!(engine.bootstrap_verifier().is_ok());
    drop((admin, sys));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
}

#[test]
fn invalid_lock_metadata_is_rejected_on_open() {
    for corruption in [
        "version",
        "missing-table",
        "bad-marker",
        "orphan",
        "bad-key",
        "orphan-bootstrap",
    ] {
        let mut fixture = Fixture::new();
        let mut sys = fixture.session();
        sql(&mut sys, "CREATE USER u IDENTIFIED BY 'synthetic'");
        sql(&mut sys, "ALTER USER u LOCK");
        drop(sys);
        fixture.engine.take();
        {
            let db = crate::common::physical::open(&fixture.path);
            match corruption {
                "version" => db
                    .put(
                        crate::common::physical::key("format", b"version"),
                        30u64.to_le_bytes(),
                    )
                    .unwrap(),
                "missing-table" => crate::common::physical::delete_table(&db, "user_locks_v1"),
                _ => {
                    let keys = crate::common::physical::keys_in(&db, "user_locks_v1");
                    let (key, value) = match corruption {
                        "bad-marker" => (keys.first().unwrap().as_str(), 2u8),
                        "orphan" => ("u0000000000000000/missing", 1),
                        "bad-key" => ("u0/nope", 1),
                        "orphan-bootstrap" => ("b", 1),
                        _ => unreachable!(),
                    };
                    db.put(
                        crate::common::physical::key("user_locks_v1", key.as_bytes()),
                        [value],
                    )
                    .unwrap();
                }
            }
        }
        assert!(Engine::open(&fixture.path).is_err(), "{corruption}");
    }
}
