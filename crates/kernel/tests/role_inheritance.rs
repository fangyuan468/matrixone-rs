mod common;

use common::{Fixture, sql};
use mors_kernel::engine::Engine;
use redb::{Database, TableDefinition};

#[test]
fn inherited_privileges_are_scoped_atomic_revocable_and_durable() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    sql(&mut admin, "CREATE ROLE r,s,t");
    sql(
        &mut admin,
        "CREATE USER u IDENTIFIED BY 'synthetic', v IDENTIFIED BY 'synthetic', w IDENTIFIED BY 'synthetic'",
    );
    sql(&mut admin, "GRANT CREATE DATABASE ON ACCOUNT * TO r");
    sql(&mut admin, "GRANT t TO u");
    sql(&mut admin, "GRANT r TO w");
    let identity = engine
        .internal_account_user("sys", "u", Some("t"))
        .unwrap()
        .unwrap()
        .session;
    let mut member = engine.session_for_user(identity).unwrap();
    let owner_identity = engine
        .internal_account_user("sys", "w", Some("r"))
        .unwrap()
        .unwrap()
        .session;
    let mut owner = engine.session_for_user(owner_identity).unwrap();
    sql(&mut owner, "CREATE DATABASE inherited_objects");
    sql(&mut owner, "CREATE TABLE inherited_objects.t (a INT)");
    sql(&mut owner, "INSERT INTO inherited_objects.t VALUES (1)");
    assert!(
        member
            .execute("CREATE DATABASE denied", &[], false)
            .is_err()
    );
    assert!(
        member
            .execute("SELECT * FROM inherited_objects.t", &[], false)
            .is_err()
    );
    sql(&mut admin, "GRANT r TO s");
    sql(&mut admin, "GRANT s TO t");
    sql(&mut member, "CREATE DATABASE inherited");
    assert!(member.execute("USE inherited_objects", &[], false).is_err());
    assert!(
        member
            .execute("DROP DATABASE inherited_objects", &[], false)
            .is_err()
    );
    assert_eq!(
        sql(&mut member, "SELECT * FROM inherited_objects.t")
            .rows
            .len(),
        1
    );
    sql(&mut member, "INSERT INTO inherited_objects.t VALUES (2)");
    sql(
        &mut member,
        "CREATE TABLE inherited_objects.created (a INT)",
    );
    sql(&mut member, "DROP TABLE inherited_objects.created");
    assert!(engine.internal_account_user("sys", "u", Some("r")).is_err());
    assert_eq!(
        admin.execute("GRANT t TO r", &[], false).unwrap_err().code,
        4027
    );
    assert_eq!(
        admin.execute("GRANT r TO r", &[], false).unwrap_err().code,
        4027
    );
    // A later cycle must roll back earlier user grants in the same statement.
    assert_eq!(
        admin
            .execute("GRANT r,t TO v,s", &[], false)
            .unwrap_err()
            .code,
        4027
    );
    assert!(engine.internal_account_user("sys", "v", Some("r")).is_err());
    assert!(engine.internal_account_user("sys", "v", Some("t")).is_err());
    sql(&mut admin, "REVOKE s FROM t");
    assert!(
        member
            .execute("CREATE DATABASE revoked", &[], false)
            .is_err()
    );
    assert!(
        member
            .execute("SELECT * FROM inherited_objects.t", &[], false)
            .is_err()
    );
    sql(&mut admin, "GRANT s TO t");
    assert_eq!(
        sql(&mut member, "SELECT * FROM inherited_objects.t")
            .rows
            .len(),
        2
    );
    drop((owner, member, admin));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    let identity = engine
        .internal_account_user("sys", "u", Some("t"))
        .unwrap()
        .unwrap()
        .session;
    let mut member = engine.session_for_user(identity).unwrap();
    assert_eq!(
        sql(&mut member, "SELECT * FROM inherited_objects.t")
            .rows
            .len(),
        2
    );
    let mut admin = engine.session();
    sql(&mut admin, "DROP ROLE s");
    assert!(
        member
            .execute("SELECT * FROM inherited_objects.t", &[], false)
            .is_err()
    );
    sql(&mut admin, "CREATE ROLE s");
    assert!(
        member
            .execute("SELECT * FROM inherited_objects.t", &[], false)
            .is_err()
    );
    drop((member, admin));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
}

#[test]
fn malformed_or_cyclic_inheritance_catalog_fails_closed() {
    const EDGES: TableDefinition<&str, &str> = TableDefinition::new("role_inheritance_v1");
    for corruption in ["cycle", "orphan", "name", "key"] {
        let mut fixture = Fixture::new();
        let mut admin = fixture.session();
        sql(&mut admin, "CREATE ROLE r,s");
        sql(&mut admin, "GRANT r TO s");
        drop(admin);
        fixture.engine.take();
        let db = Database::create(fixture.path.join("mors.redb")).unwrap();
        let tx = db.begin_write().unwrap();
        {
            let mut edges = tx.open_table(EDGES).unwrap();
            match corruption {
                "cycle" => {
                    edges
                        .insert("0000000000000001/0000000000000002", "s")
                        .unwrap();
                }
                "orphan" => {
                    edges
                        .insert("0000000000000002/000000000000ffff", "r")
                        .unwrap();
                }
                "name" => {
                    edges
                        .insert("0000000000000002/0000000000000001", "s")
                        .unwrap();
                }
                _ => {
                    edges.insert("malformed", "r").unwrap();
                }
            }
        }
        tx.commit().unwrap();
        drop(db);
        assert!(Engine::open(&fixture.path).is_err(), "{corruption}");
    }
}

#[test]
fn account_deletion_preserves_other_tenant_role_graphs() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut system = engine.session();
    for account in ["a", "b"] {
        sql(
            &mut system,
            &format!("CREATE ACCOUNT {account} ADMIN_NAME admin IDENTIFIED BY 'synthetic'"),
        );
        let tenant = engine
            .internal_account_admin(account, "admin")
            .unwrap()
            .unwrap()
            .tenant;
        let mut admin = engine.session_for_tenant(tenant).unwrap();
        for statement in [
            "CREATE ROLE r,s",
            "CREATE USER u IDENTIFIED BY 'synthetic'",
            "GRANT CREATE DATABASE ON ACCOUNT * TO r",
            "GRANT r TO s",
            "GRANT s TO u",
        ] {
            sql(&mut admin, statement);
        }
    }
    sql(&mut system, "DROP ACCOUNT a");
    drop(system);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    assert!(
        engine
            .internal_account_user("a", "u", Some("s"))
            .unwrap()
            .is_none()
    );
    let identity = engine
        .internal_account_user("b", "u", Some("s"))
        .unwrap()
        .unwrap()
        .session;
    let mut member = engine.session_for_user(identity).unwrap();
    sql(&mut member, "CREATE DATABASE surviving");
}

#[test]
fn tenant_role_graph_budget_is_atomic() {
    let mut fixture = Fixture::new();
    let mut admin = fixture.session();
    let sources: Vec<_> = (0..65).map(|n| format!("r{n}")).collect();
    let targets: Vec<_> = (0..64).map(|n| format!("s{n}")).collect();
    sql(
        &mut admin,
        &format!("CREATE ROLE {},{}", sources.join(","), targets.join(",")),
    );
    sql(
        &mut admin,
        &format!("GRANT {} TO {}", sources.join(","), targets[..63].join(",")),
    );
    sql(&mut admin, "GRANT r0 TO s63");
    assert_eq!(
        admin
            .execute("GRANT r1 TO s63", &[], false)
            .unwrap_err()
            .code,
        1037
    );
    // The failed insertion did not create the reverse path and the catalog remains valid.
    sql(&mut admin, "REVOKE r0 FROM s63");
    sql(&mut admin, "GRANT s63 TO r1");
    drop(admin);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
}

#[test]
#[ignore = "requires MORS_OLD_BINARY pointing at a v13 reader"]
fn previous_reader_refuses_v14() {
    let mut fixture = Fixture::new();
    let mut admin = fixture.session();
    sql(&mut admin, "CREATE ROLE r,s");
    sql(&mut admin, "GRANT r TO s");
    drop(admin);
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
            panic!("old reader did not reject v14");
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let output = child.wait_with_output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("unsupported storage format"));
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
}
