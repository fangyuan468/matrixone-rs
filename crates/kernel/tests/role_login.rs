mod common;
#[path = "common/physical.rs"]
#[allow(dead_code)]
mod physical;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};
#[cfg(not(feature = "rocks-sql"))]
use redb::{ReadableTable, TableDefinition};

#[test]
fn default_role_login_and_revocation_preserve_tenant_boundaries() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut system = fixture.session();
    sql(
        &mut system,
        "CREATE ACCOUNT a ADMIN_NAME admin IDENTIFIED BY 'secret'",
    );
    sql(
        &mut system,
        "CREATE ACCOUNT b ADMIN_NAME admin IDENTIFIED BY 'secret'",
    );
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
    sql(&mut admin, "CREATE ROLE r1");
    sql(&mut other, "CREATE ROLE r1");
    sql(
        &mut admin,
        "CREATE USER u IDENTIFIED BY 'pass' DEFAULT ROLE r1",
    );
    assert!(
        engine
            .internal_account_user("a", "u", Some("r2"))
            .unwrap()
            .is_none()
    );
    assert!(
        engine
            .internal_account_user("b", "u", None)
            .unwrap()
            .is_none()
    );
    let found = engine
        .internal_account_user("a", "u", None)
        .unwrap()
        .unwrap();
    assert_ne!(found.verifier, [0; 20]);
    let identity = found.session;
    let mut member = engine.session_for_user(identity.clone()).unwrap();
    assert_eq!(sql(&mut member, "SELECT 1").rows, vec![vec![Cell::Int(1)]]);
    for query in [
        "CREATE DATABASE denied",
        "CREATE TABLE default.t(id INT)",
        "SHOW DATABASES",
        "SELECT id FROM default.t",
        "CREATE ROLE r2",
        "GRANT CREATE DATABASE ON ACCOUNT * TO r1",
        "USE default",
    ] {
        assert_eq!(
            member.execute(query, &[], false).unwrap_err().code,
            20101,
            "{query}"
        );
    }
    // SQL constructs that could hide a table access must never pass through
    // the no-FROM allowance, even when the parser adds support in the future.
    for query in [
        "CREATE ACCOUNT illicit ADMIN_NAME a IDENTIFIED BY 'x'",
        "SELECT (SELECT id FROM default.t)",
        "SELECT 1 WHERE EXISTS (SELECT id FROM default.t)",
        "WITH x AS (SELECT id FROM default.t) SELECT 1",
        "SELECT 1 UNION SELECT id FROM default.t",
        "PREPARE p FROM 'SELECT id FROM default.t'",
        "PREPARE p FROM 'CREATE ACCOUNT illicit ADMIN_NAME a IDENTIFIED BY ''x'''",
    ] {
        assert!(member.execute(query, &[], false).is_err(), "{query}");
    }
    sql(&mut admin, "GRANT CREATE DATABASE ON ACCOUNT * TO r1");
    assert!(
        member
            .execute("CREATE DATABASE permitted", &[], true)
            .is_ok()
    );
    sql(&mut member, "PREPARE p FROM 'CREATE DATABASE prepared'");
    sql(&mut member, "CREATE DATABASE permitted");
    sql(&mut admin, "REVOKE CREATE DATABASE ON ACCOUNT * FROM r1");
    assert_eq!(
        member.execute("EXECUTE p", &[], false).unwrap_err().code,
        20101
    );
    assert_eq!(
        member
            .execute("CREATE DATABASE revoked", &[], false)
            .unwrap_err()
            .code,
        20101
    );
    assert_eq!(
        member
            .execute("CREATE DATABASE revoked", &[], true)
            .unwrap_err()
            .code,
        20101
    );
    assert!(other.execute("USE permitted", &[], false).is_err());
    sql(&mut admin, "GRANT INDEX ON TABLE *.* TO r1");
    sql(&mut admin, "REVOKE INDEX ON TABLE *.* FROM r1");
    // A missing default role must never be reinterpreted as success.
    assert!(
        admin
            .execute(
                "CREATE USER x IDENTIFIED BY 'x' DEFAULT ROLE missing",
                &[],
                false
            )
            .is_err()
    );
    drop((member, admin, other, system));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    assert!(
        engine
            .internal_account_user("a", "u", Some("r1"))
            .unwrap()
            .is_some()
    );
    let mut member = engine.session_for_user(identity).unwrap();
    assert_eq!(
        member
            .execute("CREATE DATABASE revoked", &[], false)
            .unwrap_err()
            .code,
        20101
    );
    let mut system = fixture.session();
    sql(&mut system, "DROP ACCOUNT a");
    assert!(member.execute("SELECT 1", &[], false).is_err());
    assert!(
        engine
            .internal_account_user("a", "u", None)
            .unwrap()
            .is_none()
    );
    drop((member, system));
    fixture.engine.take();
    for table in ["roles_v1", "users_v1"] {
        for key in physical::table_keys::<&[u8]>(&fixture.path, table) {
            assert!(!key.starts_with(&format!("\u{1}{a:016x}/")));
        }
    }
    assert_eq!(physical::format_version(&fixture.path), 76);
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
}

#[test]
fn corrupted_role_reference_is_rejected_on_reopen() {
    let mut fixture = Fixture::new();
    {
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
        sql(
            &mut admin,
            "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
        );
    }
    fixture.engine.take();
    #[cfg(feature = "rocks-sql")]
    {
        let db = physical::open(&fixture.path);
        let key = physical::key("users_v1", format!("\u{1}{:016x}/u", 1).as_bytes());
        let mut record: serde_json::Value =
            serde_json::from_slice(&db.get(&key).unwrap().unwrap()).unwrap();
        record["role_id"] = serde_json::json!(999);
        db.put(key, serde_json::to_vec(&record).unwrap()).unwrap();
    }
    #[cfg(not(feature = "rocks-sql"))]
    {
        let db = redb::Database::open(fixture.path.join("mors.redb")).unwrap();
        let tx = db.begin_write().unwrap();
        {
            let mut users = tx
                .open_table(TableDefinition::<&str, &[u8]>::new("users_v1"))
                .unwrap();
            let key = format!("\u{1}{:016x}/u", 1);
            let mut record: serde_json::Value =
                serde_json::from_slice(users.get(key.as_str()).unwrap().unwrap().value()).unwrap();
            record["role_id"] = serde_json::json!(999);
            let bytes = serde_json::to_vec(&record).unwrap();
            users.insert(key.as_str(), bytes.as_slice()).unwrap();
        }
        tx.commit().unwrap();
        drop(db);
    }
    assert!(Engine::open(&fixture.path).is_err());
}

#[test]
#[ignore = "requires MORS_OLD_BINARY pointing at a v9 reader"]
fn previous_reader_refuses_v10() {
    let old_binary = std::env::var("MORS_OLD_BINARY").unwrap();
    let mut fixture = Fixture::new();
    {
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
    }
    fixture.engine.take();
    let mut child = std::process::Command::new(old_binary)
        .args(["serve", "--data"])
        .arg(&fixture.path)
        .args(["--listen", "127.0.0.1:0"])
        .env("MORS_PASSWORD", "synthetic-only")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while child.try_wait().unwrap().is_none() {
        if std::time::Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("old reader did not reject v10");
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let output = child.wait_with_output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("unsupported storage format"));
    assert!(Engine::open(&fixture.path).is_ok());
}
