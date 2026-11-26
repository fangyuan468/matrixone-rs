mod common;
#[cfg(feature = "rocks-sql")]
#[path = "common/physical.rs"]
#[allow(dead_code)]
mod physical;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};
#[cfg(not(feature = "rocks-sql"))]
use redb::{Database, ReadableDatabase, TableDefinition};

#[test]
fn deletion_revokes_old_sessions_and_isolates_recreated_account() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap().clone();
    let mut system = engine.session();
    sql(&mut system, "DROP ACCOUNT IF EXISTS missing");
    assert!(system.execute("DROP ACCOUNT sys", &[], false).is_err());
    sql(
        &mut system,
        "CREATE ACCOUNT alpha ADMIN_NAME 'admin' IDENTIFIED BY 'a'",
    );
    sql(
        &mut system,
        "CREATE ACCOUNT beta ADMIN_NAME 'admin' IDENTIFIED BY 'b'",
    );
    let first_id = engine
        .internal_account_admin("alpha", "admin")
        .unwrap()
        .unwrap()
        .tenant;
    let second_id = engine
        .internal_account_admin("beta", "admin")
        .unwrap()
        .unwrap()
        .tenant;
    let mut first = engine.session_for_tenant(first_id).unwrap();
    let mut second = engine.session_for_tenant(second_id).unwrap();
    for (s, n) in [(&mut first, 11), (&mut second, 22), (&mut system, 33)] {
        sql(s, "CREATE TABLE item(id INT PRIMARY KEY, n INT)");
        sql(s, &format!("INSERT INTO item VALUES(1,{n})"));
    }
    sql(
        &mut first,
        "CREATE TABLE seq(id INT AUTO_INCREMENT PRIMARY KEY)",
    );
    sql(&mut first, "INSERT INTO seq VALUES (NULL)");
    assert!(first.execute("DROP ACCOUNT beta", &[], false).is_err());

    // An open write transaction owns the single writer. A rejected drop must
    // not remove the account or commit/roll back another session's work.
    sql(&mut first, "BEGIN");
    sql(&mut first, "UPDATE item SET n=12 WHERE id=1");
    assert_eq!(
        system
            .execute("DROP ACCOUNT alpha", &[], false)
            .unwrap_err()
            .code,
        1205
    );
    sql(&mut first, "ROLLBACK");
    sql(&mut system, "DROP ACCOUNT alpha");
    assert!(
        engine
            .internal_account_admin("alpha", "admin")
            .unwrap()
            .is_none()
    );
    assert!(engine.session_for_tenant(first_id).is_err());
    assert!(engine.create_tenant_namespace(first_id).is_err());
    for query in [
        "SELECT 1",
        "SHOW DATABASES",
        "CREATE DATABASE ghost",
        "BEGIN",
    ] {
        assert!(
            first.execute(query, &[], false).is_err(),
            "revoked session: {query}"
        );
    }
    assert_eq!(
        sql(&mut second, "SELECT n FROM item").rows,
        vec![vec![Cell::Int(22)]]
    );
    assert_eq!(
        sql(&mut system, "SELECT n FROM item").rows,
        vec![vec![Cell::Int(33)]]
    );
    assert!(system.execute("DROP ACCOUNT alpha", &[], false).is_err());
    sql(&mut system, "DROP ACCOUNT IF EXISTS alpha");

    sql(
        &mut system,
        "CREATE ACCOUNT alpha ADMIN_NAME 'admin' IDENTIFIED BY 'new'",
    );
    let new_id = engine
        .internal_account_admin("alpha", "admin")
        .unwrap()
        .unwrap()
        .tenant;
    assert!(new_id > second_id);
    let mut replacement = engine.session_for_tenant(new_id).unwrap();
    assert!(
        replacement
            .execute("SELECT n FROM item", &[], false)
            .is_err()
    );
    sql(
        &mut replacement,
        "CREATE TABLE seq(id INT AUTO_INCREMENT PRIMARY KEY)",
    );
    assert_eq!(
        sql(&mut replacement, "INSERT INTO seq VALUES (NULL)").insert_id,
        1
    );
    assert!(first.execute("SELECT 1", &[], false).is_err());
    sql(&mut system, "DROP ACCOUNT alpha");
    sql(&mut system, "DROP ACCOUNT beta");
    drop((first, second, replacement, system, engine));
    fixture.engine.take();

    // Verify physical tenant-key removal, not just that new IDs hide old rows.
    #[cfg(feature = "rocks-sql")]
    {
        let db = physical::open(&fixture.path);
        for name in ["catalog_v1", "rows_v1", "account_admins_v1", "databases_v1"] {
            assert!(
                physical::keys_in(&db, name)
                    .iter()
                    .all(|key| !key.starts_with('\x01')),
                "remaining tenant key in {name}"
            );
        }
    }
    #[cfg(not(feature = "rocks-sql"))]
    {
        let db = Database::open(fixture.path.join("mors.redb")).unwrap();
        let tx = db.begin_read().unwrap();
        for name in ["catalog_v1", "rows_v1", "account_admins_v1"] {
            let table = tx
                .open_table(TableDefinition::<&str, &[u8]>::new(name))
                .unwrap();
            if let Some(entry) = table.range("\x01".."\x02").unwrap().next() {
                let (key, _) = entry.unwrap();
                panic!("remaining key in {name}: {:?}", key.value());
            }
        }
        let databases = tx
            .open_table(TableDefinition::<&str, u8>::new("databases_v1"))
            .unwrap();
        assert!(databases.range("\x01".."\x02").unwrap().next().is_none());
        drop((databases, tx, db));
    }

    // v9 allows the last account and namespace to be removed without making
    // the database unreadable; system data and the ID high-water mark survive.
    let engine = Engine::open(&fixture.path).unwrap();
    let mut system = engine.session();
    assert_eq!(
        sql(&mut system, "SELECT n FROM item").rows,
        vec![vec![Cell::Int(33)]]
    );
    sql(
        &mut system,
        "CREATE ACCOUNT alpha ADMIN_NAME 'admin' IDENTIFIED BY 'again'",
    );
    assert!(
        engine
            .internal_account_admin("alpha", "admin")
            .unwrap()
            .unwrap()
            .tenant
            > new_id
    );
}

#[test]
fn read_only_snapshot_does_not_delay_account_revocation() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap().clone();
    let mut system = engine.session();
    sql(
        &mut system,
        "CREATE ACCOUNT alpha ADMIN_NAME 'admin' IDENTIFIED BY 'a'",
    );
    let tenant_id = engine
        .internal_account_admin("alpha", "admin")
        .unwrap()
        .unwrap()
        .tenant;
    let mut tenant = engine.session_for_tenant(tenant_id).unwrap();
    sql(&mut tenant, "BEGIN");
    sql(&mut tenant, "SELECT 1");

    // A stable data snapshot keeps no writer permit. Identity is checked
    // against the latest commit so the dropped tenant cannot keep using it.
    sql(&mut system, "DROP ACCOUNT alpha");
    assert_eq!(
        tenant.execute("SELECT 1", &[], false).unwrap_err().code,
        1045
    );
}

#[test]
#[ignore = "requires MORS_OLD_BINARY pointing at a v8 reader"]
fn previous_reader_refuses_v9_after_last_account_deleted() {
    let old_binary = std::env::var("MORS_OLD_BINARY").unwrap();
    let mut fixture = Fixture::new();
    {
        let mut system = fixture.session();
        sql(
            &mut system,
            "CREATE ACCOUNT alpha ADMIN_NAME 'admin' IDENTIFIED BY 'synthetic'",
        );
        sql(&mut system, "DROP ACCOUNT alpha");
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
            panic!("old reader did not reject v9");
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let output = child.wait_with_output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("unsupported storage format"));
    assert!(Engine::open(&fixture.path).is_ok());
}
