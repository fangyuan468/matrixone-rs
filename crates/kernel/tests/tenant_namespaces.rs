mod common;
#[path = "common/physical.rs"]
#[allow(dead_code)]
mod physical;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};
#[cfg(not(feature = "rocks-sql"))]
use redb::{Database, TableDefinition};

#[test]
fn namespaces_isolate_catalog_rows_transactions_sequences_and_restart() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    assert!(engine.session_for_tenant(1).is_err());
    assert!(engine.create_tenant_namespace(0).is_err());
    engine.create_tenant_namespace(1).unwrap();
    engine.create_tenant_namespace(u64::MAX).unwrap();
    assert!(engine.create_tenant_namespace(1).is_err());
    assert!(engine.session_for_tenant(2).is_err());

    let mut system = engine.session();
    let mut a = engine.session_for_tenant(1).unwrap();
    let mut b = engine.session_for_tenant(u64::MAX).unwrap();
    for (session, value) in [(&mut system, 10), (&mut a, 20), (&mut b, 30)] {
        sql(session, "CREATE DATABASE shared");
        sql(session, "USE shared");
        sql(
            session,
            "CREATE TABLE item(id BIGINT PRIMARY KEY, n INT UNIQUE, KEY ka(n))",
        );
        sql(session, &format!("INSERT INTO item VALUES(1,{value})"));
        sql(
            session,
            "CREATE TABLE seq(id INT AUTO_INCREMENT PRIMARY KEY, n INT)",
        );
        sql(session, "INSERT INTO seq(n) VALUES(1),(2)");
        assert_eq!(
            sql(session, "SELECT id FROM seq ORDER BY id").rows,
            vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
        );
        assert_eq!(
            sql(session, "SELECT n FROM shared.item WHERE id=1").rows,
            vec![vec![Cell::Int(value)]]
        );
    }
    sql(&mut a, "CREATE DATABASE private_a");
    sql(&mut a, "CREATE TABLE private_a.hidden(id INT PRIMARY KEY)");
    assert!(system.execute("USE private_a", &[], false).is_err());
    assert!(
        b.execute("SELECT id FROM private_a.hidden", &[], false)
            .is_err()
    );
    assert_eq!(
        sql(&mut system, "SHOW DATABASES").rows,
        vec![
            vec![Cell::Text("default".into())],
            vec![Cell::Text("information_schema".into())],
            vec![Cell::Text("mo_catalog".into())],
            vec![Cell::Text("mysql".into())],
            vec![Cell::Text("shared".into())]
        ]
    );
    assert_eq!(
        sql(&mut a, "SHOW DATABASES").rows,
        vec![
            vec![Cell::Text("default".into())],
            vec![Cell::Text("information_schema".into())],
            vec![Cell::Text("mo_catalog".into())],
            vec![Cell::Text("mysql".into())],
            vec![Cell::Text("private_a".into())],
            vec![Cell::Text("shared".into())]
        ]
    );
    assert_eq!(
        sql(&mut b, "SHOW TABLES").rows,
        vec![
            vec![Cell::Text("item".into())],
            vec![Cell::Text("seq".into())]
        ]
    );

    sql(&mut a, "BEGIN");
    sql(&mut a, "UPDATE shared.item SET n=21 WHERE id=1");
    assert_eq!(engine.create_tenant_namespace(3).unwrap_err().code, 1205);
    assert!(engine.session_for_tenant(3).is_err());
    let mut second_a = engine.session_for_tenant(1).unwrap();
    assert_eq!(
        sql(&mut second_a, "SELECT n FROM shared.item WHERE id=1").rows[0][0],
        Cell::Int(20)
    );
    assert_eq!(
        sql(&mut a, "SELECT n FROM item WHERE id=1").rows[0][0],
        Cell::Int(21)
    );
    assert_eq!(
        sql(&mut system, "SELECT n FROM item WHERE id=1").rows[0][0],
        Cell::Int(10)
    );
    assert_eq!(
        sql(&mut b, "SELECT n FROM item ORDER BY id").rows[0][0],
        Cell::Int(30)
    );
    sql(&mut a, "ROLLBACK");
    assert_eq!(
        sql(&mut a, "SELECT n FROM item WHERE id=1").rows[0][0],
        Cell::Int(20)
    );
    sql(&mut a, "BEGIN");
    sql(&mut a, "UPDATE item SET n=22 WHERE id=1");
    sql(&mut a, "COMMIT");
    assert_eq!(
        sql(&mut second_a, "SELECT n FROM shared.item WHERE id=1").rows[0][0],
        Cell::Int(22)
    );
    for (session, value) in [(&mut system, 11), (&mut a, 21), (&mut b, 31)] {
        sql(session, "CREATE TABLE no_pk(n INT UNIQUE)");
        sql(
            session,
            &format!("INSERT INTO no_pk VALUES({value}),({})", value + 1),
        );
        assert_eq!(
            sql(session, "SELECT n FROM no_pk ORDER BY n").rows,
            vec![vec![Cell::Int(value)], vec![Cell::Int(value + 1)]]
        );
        assert_eq!(sql(session, "DESC no_pk").rows.len(), 1);
    }
    sql(&mut a, "DROP TABLE no_pk");
    assert_eq!(sql(&mut system, "SELECT n FROM no_pk").rows.len(), 2);
    assert_eq!(sql(&mut b, "SELECT n FROM no_pk").rows.len(), 2);
    assert_eq!(
        b.execute("INSERT INTO no_pk VALUES(31)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    sql(&mut a, "DROP INDEX ka ON item");
    assert_eq!(sql(&mut b, "SHOW INDEX FROM item").rows.len(), 3);
    sql(&mut a, "TRUNCATE item");
    assert_eq!(
        b.execute("INSERT INTO item VALUES(2,30)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    sql(&mut a, "INSERT INTO item VALUES(2,23)");
    sql(&mut a, "DROP DATABASE shared");
    assert_eq!(
        sql(&mut system, "SELECT n FROM shared.item WHERE id=1").rows[0][0],
        Cell::Int(10)
    );
    assert_eq!(
        sql(&mut b, "SELECT n FROM shared.item WHERE id=1").rows[0][0],
        Cell::Int(30)
    );
    assert_eq!(
        system
            .execute("INSERT INTO item VALUES(2,10)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(
        b.execute("INSERT INTO item VALUES(2,30)", &[], false)
            .unwrap_err()
            .code,
        1062
    );

    drop(system);
    drop(a);
    drop(b);
    drop(second_a);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    let mut a = engine.session_for_tenant(1).unwrap();
    let mut b = engine.session_for_tenant(u64::MAX).unwrap();
    assert!(a.execute("SELECT n FROM shared.item", &[], false).is_err());
    assert_eq!(
        sql(&mut b, "SELECT n FROM shared.item WHERE id=1").rows[0][0],
        Cell::Int(30)
    );
    sql(&mut b, "INSERT INTO shared.seq(n) VALUES(3)");
    assert_eq!(
        sql(&mut b, "SELECT id FROM shared.seq ORDER BY id").rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)], vec![Cell::Int(3)]]
    );
}

#[test]
fn corrupt_namespace_metadata_is_rejected_without_repairing_it() {
    #[cfg(not(feature = "rocks-sql"))]
    const TENANTS: TableDefinition<u64, u8> = TableDefinition::new("tenants_v1");
    #[cfg(not(feature = "rocks-sql"))]
    const DATABASES: TableDefinition<&str, u8> = TableDefinition::new("databases_v1");
    for fault in [
        "missing_table",
        "missing_marker",
        "bad_marker",
        "missing_default",
    ] {
        let mut fixture = Fixture::new();
        fixture
            .engine
            .as_ref()
            .unwrap()
            .create_tenant_namespace(42)
            .unwrap();
        fixture.engine.take();
        #[cfg(feature = "rocks-sql")]
        {
            let db = physical::open(&fixture.path);
            match fault {
                "missing_table" => physical::delete_table(&db, "tenants_v1"),
                "missing_marker" => db
                    .delete(physical::key("tenants_v1", &42u64.to_be_bytes()))
                    .unwrap(),
                "bad_marker" => db
                    .put(physical::key("tenants_v1", &42u64.to_be_bytes()), [2u8])
                    .unwrap(),
                "missing_default" => db
                    .delete(physical::key(
                        "databases_v1",
                        b"\x01000000000000002a/default",
                    ))
                    .unwrap(),
                _ => unreachable!(),
            }
        }
        #[cfg(not(feature = "rocks-sql"))]
        {
            let db = Database::open(fixture.path.join("mors.redb")).unwrap();
            let tx = db.begin_write().unwrap();
            match fault {
                "missing_table" => {
                    tx.delete_table(TENANTS).unwrap();
                }
                "missing_marker" => {
                    tx.open_table(TENANTS).unwrap().remove(42).unwrap();
                }
                "bad_marker" => {
                    tx.open_table(TENANTS).unwrap().insert(42, 2).unwrap();
                }
                "missing_default" => {
                    tx.open_table(DATABASES)
                        .unwrap()
                        .remove("\x01000000000000002a/default")
                        .unwrap();
                }
                _ => unreachable!(),
            }
            tx.commit().unwrap();
        }
        assert!(Engine::open(&fixture.path).is_err(), "accepted {fault}");
        assert!(
            Engine::open(&fixture.path).is_err(),
            "silently repaired {fault}"
        );
    }
}

#[test]
#[ignore = "requires MORS_OLD_BINARY pointing at the previous released reader"]
fn previous_reader_refuses_a_v7_namespace() {
    let old_binary = std::env::var("MORS_OLD_BINARY").unwrap();
    let mut fixture = Fixture::new();
    fixture
        .engine
        .as_ref()
        .unwrap()
        .create_tenant_namespace(42)
        .unwrap();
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
            panic!("old reader did not reject the new format");
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let output = child.wait_with_output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("unsupported storage format"));
    assert!(
        Engine::open(&fixture.path)
            .unwrap()
            .session_for_tenant(42)
            .is_ok()
    );
}

#[test]
fn namespace_creation_upgrades_only_when_needed() {
    let mut fixture = Fixture::new();
    sql(
        &mut fixture.session(),
        "CREATE TABLE existing(id INT PRIMARY KEY)",
    );
    fixture.engine.take();
    let initial_version = physical::format_version(&fixture.path);
    assert!(initial_version >= 7);
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    fixture
        .engine
        .as_ref()
        .unwrap()
        .create_tenant_namespace(42)
        .unwrap();
    fixture.engine.take();
    assert_eq!(physical::format_version(&fixture.path), initial_version);
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut system = fixture.session();
    assert!(
        system
            .execute("SELECT id FROM existing", &[], false)
            .is_ok()
    );
}
