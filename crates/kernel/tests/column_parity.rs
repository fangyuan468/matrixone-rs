#[allow(dead_code)]
mod common;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine, TransactionIsolation};

#[test]
fn subscription_table_grants_are_rejected_and_reopen() {
    let fixture = Fixture::new();
    let path = fixture.path.join("subscription-grants");
    {
        let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, true).unwrap();
        let mut sys = engine.session();
        for account in ["publisher", "subscriber"] {
            sql(
                &mut sys,
                &format!("CREATE ACCOUNT {account} ADMIN_NAME admin IDENTIFIED BY 'synthetic'"),
            );
        }
        let tenant = |name| {
            engine
                .internal_account_admin(name, "admin")
                .unwrap()
                .unwrap()
                .tenant
        };
        let mut publisher = engine.session_for_tenant(tenant("publisher")).unwrap();
        let mut subscriber = engine.session_for_tenant(tenant("subscriber")).unwrap();
        for statement in [
            "CREATE DATABASE source",
            "USE source",
            "CREATE TABLE items(id INT PRIMARY KEY)",
            "INSERT INTO items VALUES (1)",
            "CREATE PUBLICATION p DATABASE source ACCOUNT subscriber",
        ] {
            sql(&mut publisher, statement);
        }
        sql(
            &mut subscriber,
            "CREATE DATABASE shared FROM publisher PUBLICATION p",
        );
        sql(&mut subscriber, "CREATE ROLE r");
        for statement in [
            "GRANT SELECT ON TABLE shared.items TO r",
            "REVOKE SELECT ON TABLE shared.items FROM r",
            "GRANT OWNERSHIP ON TABLE shared.items TO r",
        ] {
            let error = subscriber.execute(statement, &[], false).unwrap_err();
            assert!(
                error.message.contains("subscription"),
                "{statement}: {error:?}"
            );
        }
    }
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    let tenant = engine
        .internal_account_admin("subscriber", "admin")
        .unwrap()
        .unwrap()
        .tenant;
    let mut subscriber = engine.session_for_tenant(tenant).unwrap();
    assert_eq!(
        sql(&mut subscriber, "SELECT id FROM shared.items").rows,
        vec![vec![Cell::Int(1)]]
    );
}

#[test]
fn service_column_grants_and_revoke() {
    let fixture = Fixture::new();
    let path = fixture.path.join("column-grants");
    {
        let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, true).unwrap();
        let mut admin = engine.session();
        for statement in [
            "CREATE DATABASE s96_grants",
            "USE s96_grants",
            "CREATE TABLE items(id INT PRIMARY KEY)",
            "INSERT INTO items VALUES (1)",
            "CREATE ROLE s96_role",
            "CREATE USER s96_user IDENTIFIED BY 'synthetic' DEFAULT ROLE s96_role",
            "GRANT SELECT ON TABLE s96_grants.items TO s96_role WITH GRANT OPTION",
            "CREATE DATABASE s97_grants",
            "USE s97_grants",
            "CREATE TABLE items(id INT PRIMARY KEY)",
            "CREATE ROLE s97_role",
            "GRANT REFERENCE, INDEX ON TABLE s97_grants.items TO s97_role WITH GRANT OPTION",
        ] {
            sql(&mut admin, statement);
        }
        assert_eq!(sql(&mut admin, "SELECT privilege_id, obj_type, privilege_level, with_grant_option FROM mo_catalog.mo_role_privs WHERE role_name = 's96_role' ORDER BY privilege_id, privilege_level").rows, vec![vec![Cell::Int(30), Cell::Text("table".into()), Cell::Text("d.t".into()), Cell::Int(1)]]);
        assert_eq!(sql(&mut admin, "SELECT privilege_id, privilege_level, with_grant_option FROM mo_catalog.mo_role_privs WHERE role_name = 's97_role' AND privilege_id IN (35, 36) ORDER BY privilege_id").rows, vec![vec![Cell::Int(35), Cell::Text("d.t".into()), Cell::Int(1)], vec![Cell::Int(36), Cell::Text("d.t".into()), Cell::Int(1)]]);
        let identity = engine
            .internal_account_user("sys", "s96_user", None)
            .unwrap()
            .unwrap()
            .session;
        let mut reader = engine.session_for_user(identity).unwrap();
        assert_eq!(
            sql(&mut reader, "SELECT id FROM s96_grants.items").rows,
            vec![vec![Cell::Int(1)]]
        );
        sql(&mut reader, "SET SESSION transaction_read_only=1");
        sql(&mut reader, "START TRANSACTION READ ONLY");
        assert_eq!(
            reader
                .execute("INSERT INTO s96_grants.items VALUES (2)", &[], false)
                .unwrap_err()
                .code,
            20101
        );
        sql(&mut reader, "ROLLBACK");
        sql(
            &mut admin,
            "GRANT INSERT ON TABLE s96_grants.items TO s96_role",
        );
        sql(&mut reader, "START TRANSACTION READ ONLY");
        sql(&mut reader, "INSERT INTO s96_grants.items VALUES (2)");
        sql(&mut reader, "ROLLBACK");
        assert_eq!(
            sql(&mut reader, "SELECT id FROM s96_grants.items").rows,
            vec![vec![Cell::Int(1)]]
        );
        sql(
            &mut admin,
            "REVOKE SELECT ON TABLE s96_grants.items FROM s96_role",
        );
        assert!(
            reader
                .execute("SELECT id FROM s96_grants.items", &[], false)
                .is_err()
        );
    }
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    let identity = engine
        .internal_account_user("sys", "s96_user", None)
        .unwrap()
        .unwrap()
        .session;
    let mut reader = engine.session_for_user(identity).unwrap();
    assert!(
        reader
            .execute("SELECT id FROM s96_grants.items", &[], false)
            .is_err()
    );
    sql(&mut reader, "INSERT INTO s96_grants.items VALUES (3)");
}

#[test]
fn service_column_ddl_reports_the_actual_limitation() {
    let fixture = Fixture::new();
    let engine = Engine::open_service(
        &fixture.path.join("column-ddl"),
        TransactionIsolation::Snapshot,
        true,
    )
    .unwrap();
    let mut session = engine.session();
    sql(&mut session, "CREATE TABLE parent(id INT PRIMARY KEY)");
    for (statement, reason) in [
        (
            "CREATE TABLE child(id INT PRIMARY KEY, p INT, FOREIGN KEY(p) REFERENCES parent(id))",
            "foreign keys",
        ),
        (
            "CREATE TABLE indexed(id INT, KEY idx(id))",
            "indexes without a primary key",
        ),
        (
            "CREATE TABLE fulltext_test(id INT PRIMARY KEY, body TEXT, FULLTEXT INDEX ft(body))",
            "FULLTEXT indexes",
        ),
        (
            "CREATE TABLE vectors(id INT PRIMARY KEY, embedding VECF32(2), KEY embedding_ivf USING ivfflat(embedding) LISTS=1 OP_TYPE 'vector_l2_ops')",
            "IVFFLAT indexes",
        ),
    ] {
        let error = session.execute(statement, &[], false).unwrap_err();
        assert!(error.message.contains(reason), "{statement}: {error:?}");
        if reason != "indexes without a primary key" {
            assert!(!error.message.contains("indexes without a primary key"));
        }
    }
}
