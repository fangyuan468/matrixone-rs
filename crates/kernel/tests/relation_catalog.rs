mod common;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};

#[test]
fn projections_follow_objects_tenants_and_transaction_snapshots() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    engine.create_tenant_namespace(1).unwrap();
    engine.create_tenant_namespace(2).unwrap();
    let mut sys = engine.session();
    let mut a = engine.session_for_tenant(1).unwrap();
    let mut b = engine.session_for_tenant(2).unwrap();
    for session in [&mut sys, &mut a, &mut b] {
        sql(session, "CREATE DATABASE d");
    }
    sql(&mut sys, "CREATE TABLE d.system_t(id INT)");
    sql(&mut a, "CREATE TABLE d.tenant_a(id INT)");
    sql(&mut a, "CREATE VIEW d.v AS SELECT id FROM d.tenant_a");
    sql(&mut b, "CREATE TABLE d.tenant_b(id INT)");

    let query = "SELECT account_id,relname,relkind FROM mo_catalog.mo_tables WHERE reldatabase='d' ORDER BY account_id,relname";
    let text = |s: &str| Cell::Text(s.into());
    assert_eq!(
        sql(&mut sys, query).rows,
        vec![
            vec![Cell::Int(0), text("system_t"), text("r")],
            vec![Cell::Int(1), text("tenant_a"), text("r")],
            vec![Cell::Int(1), text("v"), text("v")],
            vec![Cell::Int(2), text("tenant_b"), text("r")],
        ]
    );
    assert_eq!(
        sql(&mut a, query).rows,
        vec![
            vec![Cell::Int(1), text("tenant_a"), text("r")],
            vec![Cell::Int(1), text("v"), text("v")],
        ]
    );
    assert_eq!(
        sql(&mut b, query).rows,
        vec![vec![Cell::Int(2), text("tenant_b"), text("r")]]
    );
    let db_query = "SELECT account_id,datname FROM mo_catalog.mo_database WHERE datname IN ('d','mo_catalog') ORDER BY account_id,datname";
    assert_eq!(
        sql(&mut a, db_query).rows,
        vec![
            vec![Cell::Int(0), text("mo_catalog")],
            vec![Cell::Int(1), text("d")]
        ]
    );
    assert_eq!(sql(&mut sys, db_query).rows.len(), 4);
    let virtual_query = "SELECT account_id,relname FROM mo_catalog.mo_tables WHERE reldatabase='mo_catalog' ORDER BY account_id,relname";
    let virtual_rows = sql(&mut a, virtual_query).rows;
    assert_eq!(
        virtual_rows,
        vec![
            vec![Cell::Int(0), text("mo_database")],
            vec![Cell::Int(0), text("mo_tables")],
            vec![Cell::Int(1), text("mo_indexes")],
            vec![Cell::Int(1), text("mo_role")],
            vec![Cell::Int(1), text("mo_user")],
        ]
    );
    assert!(
        sys.execute("SELECT * FROM mo_catalog.mo_tables", &[], false)
            .is_err()
    );
    assert!(
        sys.execute("SELECT rel_id FROM mo_catalog.mo_tables", &[], false)
            .is_err()
    );
    assert!(
        sys.execute("SELECT attname FROM mo_catalog.mo_columns", &[], false)
            .is_err()
    );
    assert!(
        sys.execute("DELETE FROM mo_catalog.mo_tables", &[], false)
            .is_err()
    );

    sql(&mut a, "BEGIN");
    sql(&mut a, "CREATE TABLE d.uncommitted(id INT)");
    assert_eq!(sql(&mut a, query).rows.len(), 3);
    assert_eq!(sql(&mut sys, query).rows.len(), 4);
    sql(&mut a, "ROLLBACK");
    assert_eq!(sql(&mut a, query).rows.len(), 2);
    sql(&mut a, "DROP VIEW d.v");
    sql(&mut b, "DROP DATABASE d");
    assert_eq!(sql(&mut sys, query).rows.len(), 2);
    drop((a, b, sys));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut sys = fixture.session();
    assert_eq!(sql(&mut sys, query).rows.len(), 2);
}

#[test]
fn shared_catalog_grants_are_scoped_and_survive_restart() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut sys = engine.session();
    for statement in [
        "CREATE ROLE r",
        "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
        "CREATE ACCOUNT acct ADMIN_NAME admin IDENTIFIED BY 'synthetic'",
    ] {
        sql(&mut sys, statement);
    }
    let tenant = engine
        .internal_account_admin("acct", "admin")
        .unwrap()
        .unwrap()
        .tenant;
    let mut admin = engine.session_for_tenant(tenant).unwrap();
    for statement in [
        "CREATE ROLE r",
        "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
        "CREATE DATABASE private_d",
        "CREATE TABLE private_d.t(id INT)",
        "GRANT SELECT ON TABLE mo_catalog.mo_indexes TO r",
    ] {
        sql(&mut admin, statement);
    }
    assert!(
        admin
            .execute(
                "GRANT SELECT ON TABLE mo_catalog.mo_tables TO r",
                &[],
                false
            )
            .is_err()
    );
    assert!(
        admin
            .execute(
                "GRANT SELECT ON TABLE mo_catalog.mo_database TO r",
                &[],
                false
            )
            .is_err()
    );
    let identity = engine
        .internal_account_user("acct", "u", Some("r"))
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(identity).unwrap();
    let query = "SELECT relname FROM mo_catalog.mo_tables WHERE reldatabase='private_d'";
    assert!(user.execute(query, &[], false).is_err());
    assert_eq!(
        sql(&mut user, "SELECT name FROM mo_catalog.mo_indexes").rows,
        Vec::<Vec<Cell>>::new()
    );
    sql(&mut admin, "GRANT SELECT ON TABLE mo_catalog.* TO r");
    assert_eq!(
        sql(&mut user, query).rows,
        vec![vec![Cell::Text("t".into())]]
    );
    sql(&mut admin, "REVOKE SELECT ON TABLE mo_catalog.* FROM r");
    assert!(user.execute(query, &[], false).is_err());

    let identity = engine
        .internal_account_user("sys", "u", Some("r"))
        .unwrap()
        .unwrap()
        .session;
    let mut sys_user = engine.session_for_user(identity).unwrap();
    assert!(sys_user.execute(query, &[], false).is_err());
    sql(&mut sys, "GRANT SELECT ON TABLE mo_catalog.mo_indexes TO r");
    assert_eq!(
        sql(&mut sys_user, "SELECT name FROM mo_catalog.mo_indexes").rows,
        Vec::<Vec<Cell>>::new()
    );
    sql(&mut sys, "GRANT SELECT ON TABLE mo_catalog.mo_tables TO r");
    sql(
        &mut sys,
        "GRANT SELECT ON TABLE mo_catalog.mo_database TO r",
    );
    assert_eq!(
        sql(&mut sys_user, query).rows,
        vec![vec![Cell::Text("t".into())]]
    );
    drop((admin, sys, user, sys_user));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    let identity = engine
        .internal_account_user("sys", "u", Some("r"))
        .unwrap()
        .unwrap()
        .session;
    let mut sys_user = engine.session_for_user(identity).unwrap();
    assert_eq!(
        sql(&mut sys_user, query).rows,
        vec![vec![Cell::Text("t".into())]]
    );
    assert_eq!(
        sql(&mut sys_user, "SELECT name FROM mo_catalog.mo_indexes").rows,
        Vec::<Vec<Cell>>::new()
    );
    let mut sys = engine.session();
    sql(
        &mut sys,
        "REVOKE SELECT ON TABLE mo_catalog.mo_tables FROM r",
    );
    sql(
        &mut sys,
        "REVOKE SELECT ON TABLE mo_catalog.mo_indexes FROM r",
    );
    assert!(sys_user.execute(query, &[], false).is_err());
    assert!(
        sys_user
            .execute("SELECT name FROM mo_catalog.mo_indexes", &[], false)
            .is_err()
    );
}

#[test]
fn unrepresentable_tenant_id_is_rejected_without_wrapping() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    engine.create_tenant_namespace(u64::MAX).unwrap();
    let mut session = engine.session_for_tenant(u64::MAX).unwrap();
    let error = session
        .execute("SELECT account_id FROM mo_catalog.mo_database", &[], false)
        .unwrap_err();
    assert_eq!(error.code, 1235);
}

#[test]
fn mo_indexes_projects_existing_keys_in_the_same_transaction_and_tenant_scope() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    engine.create_tenant_namespace(1).unwrap();
    let mut sys = engine.session();
    let mut tenant = engine.session_for_tenant(1).unwrap();
    for session in [&mut sys, &mut tenant] {
        sql(session, "CREATE DATABASE d");
        sql(session, "USE d");
    }
    for statement in [
        "CREATE TABLE t(id VARCHAR(20) PRIMARY KEY, value INT, u INT)",
        "CREATE INDEX idx_value ON t(value)",
        "CREATE UNIQUE INDEX idx_u ON t(u)",
    ] {
        sql(&mut sys, statement);
    }
    for statement in [
        "CREATE TABLE other(a INT, b INT, value INT, PRIMARY KEY(a,b))",
        "CREATE INDEX idx_c ON other(value)",
    ] {
        sql(&mut tenant, statement);
    }

    let text = |value: &str| Cell::Text(value.into());
    let query = "SELECT name,type,column_name,ordinal_position FROM mo_catalog.mo_indexes WHERE name='idx_value' ORDER BY ordinal_position";
    let expected_regular = vec![
        vec![
            text("idx_value"),
            text("MULTIPLE"),
            text("value"),
            Cell::Int(1),
        ],
        vec![
            text("idx_value"),
            text("MULTIPLE"),
            text("__mo_alias_id"),
            Cell::Int(2),
        ],
    ];
    assert_eq!(sql(&mut sys, query).rows, expected_regular);
    let unique =
        "SELECT column_name,ordinal_position FROM mo_catalog.mo_indexes WHERE name='idx_u'";
    assert_eq!(
        sql(&mut sys, unique).rows,
        vec![vec![text("u"), Cell::Int(1)]]
    );
    let primary = "SELECT column_name,type FROM mo_catalog.mo_indexes WHERE name='PRIMARY' AND column_name='id'";
    assert_eq!(
        sql(&mut sys, primary).rows,
        vec![vec![text("id"), text("PRIMARY")]]
    );
    let composite = "SELECT column_name,ordinal_position FROM mo_catalog.mo_indexes WHERE name='idx_c' ORDER BY ordinal_position";
    let expected_composite = vec![
        vec![text("value"), Cell::Int(1)],
        vec![text("__mo_alias___mo_cpkey_col"), Cell::Int(2)],
    ];
    assert_eq!(sql(&mut tenant, composite).rows, expected_composite);
    assert_eq!(sql(&mut sys, composite).rows, expected_composite);
    assert_eq!(sql(&mut tenant, query).rows, Vec::<Vec<Cell>>::new());

    let metadata = "SELECT algo,algo_table_type,algo_params,is_visible,hidden,comment,options,index_table_name FROM mo_catalog.mo_indexes WHERE name='idx_value' AND column_name='value'";
    assert_eq!(
        sql(&mut sys, metadata).rows,
        vec![vec![
            text(""),
            text(""),
            text(""),
            Cell::Int(1),
            Cell::Int(0),
            text(""),
            Cell::Null,
            Cell::Null,
        ]]
    );

    drop((sys, tenant));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    let mut sys = engine.session();
    let mut tenant = engine.session_for_tenant(1).unwrap();
    assert_eq!(sql(&mut sys, query).rows, expected_regular);
    assert_eq!(sql(&mut tenant, composite).rows, expected_composite);

    sql(&mut sys, "USE d");
    sql(&mut sys, "BEGIN");
    sql(&mut sys, "CREATE INDEX idx_tx ON t(value)");
    assert_eq!(
        sql(
            &mut sys,
            "SELECT count(*) FROM mo_catalog.mo_indexes WHERE name='idx_tx'"
        )
        .rows,
        vec![vec![Cell::Int(2)]]
    );
    sql(&mut sys, "ROLLBACK");
    assert!(
        sql(
            &mut sys,
            "SELECT column_name FROM mo_catalog.mo_indexes WHERE name='idx_tx'"
        )
        .rows
        .is_empty()
    );
    sql(&mut sys, "ALTER TABLE t DROP COLUMN value");
    assert!(
        sql(
            &mut sys,
            "SELECT column_name FROM mo_catalog.mo_indexes WHERE name='idx_value'"
        )
        .rows
        .is_empty()
    );

    for statement in [
        "SELECT id FROM mo_catalog.mo_indexes",
        "SELECT table_id FROM mo_catalog.mo_indexes",
        "SELECT database_id FROM mo_catalog.mo_indexes",
        "SELECT * FROM mo_catalog.mo_indexes",
        "DELETE FROM mo_catalog.mo_indexes",
    ] {
        assert!(sys.execute(statement, &[], false).is_err(), "{statement}");
    }
}
