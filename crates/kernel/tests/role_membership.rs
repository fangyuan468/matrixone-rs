mod common;
#[path = "common/physical.rs"]
#[allow(dead_code)]
mod physical;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};
#[cfg(not(feature = "rocks-sql"))]
use redb::TableDefinition;

fn text(value: &str) -> Cell {
    Cell::Text(value.to_owned())
}

#[test]
fn batch_role_membership_validates_all_targets_and_is_durable() {
    let mut fixture = Fixture::new();
    let mut sys = fixture.session();
    sql(&mut sys, "CREATE ROLE r,s");
    sql(
        &mut sys,
        "CREATE USER u IDENTIFIED BY 'synthetic', v IDENTIFIED BY 'synthetic'",
    );
    let many_roles = vec!["r"; 65].join(",");
    let many_users = vec!["u"; 65].join(",");
    let over_budget = format!("GRANT {many_roles} TO {many_users}");
    assert_eq!(
        sys.execute(&over_budget, &[], false).unwrap_err().code,
        1037
    );
    assert!(sys.execute("GRANT r,s TO u,missing", &[], false).is_err());
    assert!(sys.execute("GRANT r,missing TO u,v", &[], false).is_err());
    let engine = fixture.engine.as_ref().unwrap();
    for user in ["u", "v"] {
        for role in ["r", "s"] {
            assert!(
                engine
                    .internal_account_user("sys", user, Some(role))
                    .is_err()
            );
        }
    }
    sql(&mut sys, "GRANT r,s TO u,v,v");
    assert!(
        sys.execute("REVOKE r,s FROM u,missing", &[], false)
            .is_err()
    );
    for user in ["u", "v"] {
        for role in ["r", "s"] {
            assert!(
                engine
                    .internal_account_user("sys", user, Some(role))
                    .unwrap()
                    .is_some()
            );
        }
    }
    drop(sys);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    for user in ["u", "v"] {
        for role in ["r", "s"] {
            assert!(
                engine
                    .internal_account_user("sys", user, Some(role))
                    .unwrap()
                    .is_some()
            );
        }
    }
    let mut sys = engine.session();
    sql(&mut sys, "REVOKE r,s FROM u,v,v");
    for user in ["u", "v"] {
        for role in ["r", "s"] {
            assert!(
                engine
                    .internal_account_user("sys", user, Some(role))
                    .is_err()
            );
        }
    }
}

#[test]
fn public_and_membership_are_scoped_revocable_and_durable() {
    let mut fixture = Fixture::new();
    let mut system = fixture.session();
    for account in ["a", "b"] {
        sql(
            &mut system,
            &format!("CREATE ACCOUNT {account} ADMIN_NAME admin IDENTIFIED BY 'synthetic'"),
        );
    }
    let engine = fixture.engine.as_ref().unwrap();
    let a = engine
        .internal_account_admin("a", "admin")
        .unwrap()
        .unwrap()
        .tenant;
    let b = engine
        .internal_account_admin("b", "admin")
        .unwrap()
        .unwrap()
        .tenant;
    let mut admin = engine.session_for_tenant(a).unwrap();
    let mut other = engine.session_for_tenant(b).unwrap();
    for session in [&mut admin, &mut other] {
        sql(session, "CREATE ROLE r,s");
        sql(session, "GRANT CREATE DATABASE ON ACCOUNT * TO r");
        sql(session, "CREATE USER u IDENTIFIED BY 'synthetic'");
    }
    let first = engine
        .internal_account_user("a", "u", None)
        .unwrap()
        .unwrap();
    sql(
        &mut admin,
        "CREATE USER IF NOT EXISTS u IDENTIFIED BY 'different'",
    );
    assert_eq!(
        first.verifier,
        engine
            .internal_account_user("a", "u", None)
            .unwrap()
            .unwrap()
            .verifier
    );
    let mut public = engine.session_for_user(first.session).unwrap();
    assert_eq!(
        public
            .execute("CREATE DATABASE denied", &[], false)
            .unwrap_err()
            .code,
        20101
    );
    assert!(engine.internal_account_user("a", "u", Some("r")).is_err());
    assert!(admin.execute("GRANT r,missing TO u", &[], false).is_err());
    assert!(engine.internal_account_user("a", "u", Some("r")).is_err());
    sql(&mut admin, "GRANT r,s TO u");
    assert!(engine.internal_account_user("b", "u", Some("r")).is_err());
    let identity = engine
        .internal_account_user("a", "u", Some("r"))
        .unwrap()
        .unwrap()
        .session;
    let mut member = engine.session_for_user(identity.clone()).unwrap();
    sql(&mut member, "CREATE DATABASE mine");
    sql(&mut admin, "REVOKE r FROM u");
    assert_eq!(
        member
            .execute("CREATE DATABASE denied_after_revoke", &[], false)
            .unwrap_err()
            .code,
        20101
    );
    assert!(engine.internal_account_user("a", "u", Some("r")).is_err());
    sql(&mut admin, "GRANT r TO u");
    sql(&mut member, "CREATE DATABASE after_regrant");
    sql(
        &mut admin,
        "CREATE USER v IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
    );
    sql(&mut admin, "REVOKE r FROM v");
    assert!(engine.internal_account_user("a", "v", Some("r")).is_err());
    let revoked = engine
        .internal_account_user("a", "v", None)
        .unwrap()
        .unwrap()
        .session;
    let mut default = engine.session_for_user(revoked).unwrap();
    assert_eq!(
        default
            .execute("CREATE DATABASE revoked_default", &[], false)
            .unwrap_err()
            .code,
        20101
    );
    assert!(
        engine
            .internal_account_user("a", "v", Some("public"))
            .unwrap()
            .is_some()
    );
    sql(&mut admin, "GRANT r TO v");
    sql(&mut default, "CREATE DATABASE default_regranted");
    drop((public, member, default, admin, other, system));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session_for_tenant(a).unwrap();
    assert!(
        engine
            .internal_account_user("a", "u", Some("r"))
            .unwrap()
            .is_some()
    );
    sql(&mut admin, "DROP ROLE r");
    sql(&mut admin, "CREATE ROLE r");
    assert!(engine.internal_account_user("a", "u", Some("r")).is_err());
    assert!(engine.session_for_user(identity).is_err());
    sql(&mut admin, "GRANT r TO v");
    assert!(
        engine
            .internal_account_user("a", "v", Some("r"))
            .unwrap()
            .is_some()
    );
    assert!(engine.internal_account_user("a", "v", None).is_err());
    sql(&mut admin, "DROP USER u");
    sql(&mut admin, "CREATE USER u IDENTIFIED BY 'synthetic'");
    assert!(engine.internal_account_user("a", "u", Some("s")).is_err());
    let mut system = fixture.session();
    sql(&mut system, "DROP ACCOUNT a");
    drop((admin, system));
    fixture.engine.take();
    for key in physical::table_keys::<bool>(&fixture.path, "role_memberships_v1") {
        assert!(!key.starts_with(&format!("\u{1}{a:016x}/")));
    }
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
}

#[test]
fn account_admin_role_grants_are_atomic_durable_and_scoped() {
    let mut fixture = Fixture::new();
    let mut system = fixture.session();
    for account in ["a", "b"] {
        sql(
            &mut system,
            &format!("CREATE ACCOUNT {account} ADMIN_NAME admin IDENTIFIED BY 'synthetic'"),
        );
    }
    let engine = fixture.engine.as_ref().unwrap();
    let a = engine
        .internal_account_admin("a", "admin")
        .unwrap()
        .unwrap()
        .tenant;
    let b = engine
        .internal_account_admin("b", "admin")
        .unwrap()
        .unwrap()
        .tenant;
    let mut admin = engine.session_for_tenant(a).unwrap();
    let mut other = engine.session_for_tenant(b).unwrap();
    for session in [&mut admin, &mut other] {
        sql(session, "CREATE ROLE moi_role_1,moi_role_2");
    }

    let grants = "SELECT r.role_name,g.with_grant_option FROM mo_catalog.mo_user_grant g JOIN mo_catalog.mo_role r ON g.role_id=r.role_id JOIN mo_catalog.mo_user u ON g.user_id=u.user_id WHERE u.user_name='admin' ORDER BY r.role_id";
    let builtins = vec![
        vec![text("public"), Cell::Int(1)],
        vec![text("accountadmin"), Cell::Int(1)],
    ];
    assert_eq!(sql(&mut admin, grants).rows, builtins);
    assert!(
        admin
            .execute("GRANT moi_role_1,missing TO admin", &[], false)
            .is_err()
    );
    assert!(
        admin
            .execute("GRANT moi_role_1 TO admin,missing", &[], false)
            .is_err()
    );
    assert_eq!(sql(&mut admin, grants).rows, builtins);

    sql(&mut admin, "GRANT moi_role_1 TO admin WITH GRANT OPTION");
    let granted = vec![
        vec![text("public"), Cell::Int(1)],
        vec![text("accountadmin"), Cell::Int(1)],
        vec![text("moi_role_1"), Cell::Int(1)],
    ];
    assert_eq!(sql(&mut admin, grants).rows, granted);
    assert_eq!(sql(&mut other, grants).rows, builtins);

    drop((admin, other, system));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session_for_tenant(a).unwrap();
    let mut other = engine.session_for_tenant(b).unwrap();
    assert_eq!(sql(&mut admin, grants).rows, granted);
    sql(&mut admin, "REVOKE moi_role_1 FROM admin");
    assert_eq!(sql(&mut admin, grants).rows, builtins);

    sql(&mut admin, "GRANT moi_role_1,moi_role_2 TO admin");
    sql(&mut admin, "DROP ROLE moi_role_1");
    let remaining = vec![
        vec![text("public"), Cell::Int(1)],
        vec![text("accountadmin"), Cell::Int(1)],
        vec![text("moi_role_2"), Cell::Int(0)],
    ];
    assert_eq!(sql(&mut admin, grants).rows, remaining);
    assert_eq!(sql(&mut other, grants).rows, builtins);
    drop((admin, other));

    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut system = fixture.session();
    sql(&mut system, "DROP ACCOUNT a");
    drop(system);
    fixture.engine.take();
    for key in physical::table_keys::<bool>(&fixture.path, "role_memberships_v1") {
        assert!(!key.starts_with(&format!("\u{1}{a:016x}/")));
    }
    assert_eq!(physical::format_version(&fixture.path), 77);
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
}

#[test]
fn account_admin_membership_is_rejected_before_v77() {
    let mut fixture = Fixture::new();
    let mut system = fixture.session();
    sql(
        &mut system,
        "CREATE ACCOUNT a ADMIN_NAME admin IDENTIFIED BY 'synthetic'",
    );
    let tenant = fixture
        .engine
        .as_ref()
        .unwrap()
        .internal_account_admin("a", "admin")
        .unwrap()
        .unwrap()
        .tenant;
    sql(&mut system, "CREATE ROLE r");
    drop(system);
    fixture.engine.take();
    #[cfg(feature = "rocks-sql")]
    physical::open(&fixture.path)
        .put(
            physical::key(
                "role_memberships_v1",
                format!("\u{1}{tenant:016x}/0000000000000000/0000000000000001").as_bytes(),
            ),
            [0u8],
        )
        .unwrap();
    #[cfg(not(feature = "rocks-sql"))]
    {
        let db = redb::Database::open(fixture.path.join("mors.redb")).unwrap();
        let tx = db.begin_write().unwrap();
        tx.open_table(TableDefinition::<&str, bool>::new("role_memberships_v1"))
            .unwrap()
            .insert(
                format!("\u{1}{tenant:016x}/0000000000000000/0000000000000001").as_str(),
                false,
            )
            .unwrap();
        tx.commit().unwrap();
        drop(db);
    }
    assert!(Engine::open(&fixture.path).is_err());
}

#[test]
fn orphan_membership_is_rejected_on_open() {
    let mut fixture = Fixture::new();
    let mut sys = fixture.session();
    sql(&mut sys, "CREATE ROLE r");
    sql(&mut sys, "CREATE USER u IDENTIFIED BY 'synthetic'");
    sql(&mut sys, "GRANT r TO u");
    drop(sys);
    fixture.engine.take();
    #[cfg(feature = "rocks-sql")]
    physical::open(&fixture.path)
        .put(
            physical::key("role_memberships_v1", b"0000000000009999/0000000000000001"),
            [1u8],
        )
        .unwrap();
    #[cfg(not(feature = "rocks-sql"))]
    {
        let db = redb::Database::open(fixture.path.join("mors.redb")).unwrap();
        let tx = db.begin_write().unwrap();
        tx.open_table(TableDefinition::<&str, bool>::new("role_memberships_v1"))
            .unwrap()
            .insert("0000000000009999/0000000000000001", true)
            .unwrap();
        tx.commit().unwrap();
        drop(db);
    }
    assert!(Engine::open(&fixture.path).is_err());
}

#[test]
fn legacy_exhausted_ids_cannot_collide_with_public() {
    let mut fixture = Fixture::new();
    let mut sys = fixture.session();
    sql(&mut sys, "CREATE ROLE r");
    sql(
        &mut sys,
        "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
    );
    drop(sys);
    fixture.engine.take();
    #[cfg(feature = "rocks-sql")]
    physical::open(&fixture.path)
        .put(
            physical::key("format", b"last_principal_id"),
            u64::MAX.to_le_bytes(),
        )
        .unwrap();
    #[cfg(not(feature = "rocks-sql"))]
    {
        let db = redb::Database::open(fixture.path.join("mors.redb")).unwrap();
        let tx = db.begin_write().unwrap();
        tx.open_table(TableDefinition::<&str, u64>::new("format"))
            .unwrap()
            .insert("last_principal_id", u64::MAX)
            .unwrap();
        tx.commit().unwrap();
        drop(db);
    }
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    assert!(
        engine
            .internal_account_user("sys", "u", None)
            .unwrap()
            .is_some()
    );
    assert!(
        engine
            .internal_account_user("sys", "u", Some("public"))
            .is_err()
    );
    let mut sys = fixture.session();
    assert!(
        sys.execute("CREATE USER x IDENTIFIED BY 'synthetic'", &[], false)
            .is_err()
    );
}

#[test]
#[ignore = "requires MORS_OLD_BINARY pointing at a v76 reader"]
fn previous_reader_refuses_v77() {
    let mut fixture = Fixture::new();
    let mut system = fixture.session();
    sql(
        &mut system,
        "CREATE ACCOUNT a ADMIN_NAME admin IDENTIFIED BY 'synthetic'",
    );
    let tenant = fixture
        .engine
        .as_ref()
        .unwrap()
        .internal_account_admin("a", "admin")
        .unwrap()
        .unwrap()
        .tenant;
    let mut admin = fixture
        .engine
        .as_ref()
        .unwrap()
        .session_for_tenant(tenant)
        .unwrap();
    sql(&mut admin, "CREATE ROLE r");
    sql(&mut admin, "GRANT r TO admin");
    drop((admin, system));
    fixture.engine.take();
    let mut child = std::process::Command::new(std::env::var("MORS_OLD_BINARY").unwrap())
        .args(["serve", "--data"])
        .arg(&fixture.path)
        .args(["--listen", "127.0.0.1:0"])
        .env("MORS_PASSWORD", "synthetic")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while child.try_wait().unwrap().is_none() {
        if std::time::Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("old reader did not reject v77");
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let output = child.wait_with_output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("unsupported storage format"));
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
}

#[test]
#[ignore = "requires MORS_OLD_BINARY pointing at a v12 reader"]
fn previous_reader_refuses_v13() {
    let mut fixture = Fixture::new();
    let mut sys = fixture.session();
    sql(&mut sys, "CREATE USER u IDENTIFIED BY 'synthetic'");
    drop(sys);
    fixture.engine.take();
    let mut child = std::process::Command::new(std::env::var("MORS_OLD_BINARY").unwrap())
        .args(["serve", "--data"])
        .arg(&fixture.path)
        .args(["--listen", "127.0.0.1:0"])
        .env("MORS_PASSWORD", "synthetic")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while child.try_wait().unwrap().is_none() {
        if std::time::Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("old reader did not reject v13");
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let output = child.wait_with_output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("unsupported storage format"));
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
}
