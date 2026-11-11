mod common;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};
use redb::{Database, ReadableTable, TableDefinition};

fn text(value: &str) -> Cell {
    Cell::Text(value.into())
}

#[test]
fn tables_follow_the_current_tenant_and_real_object_lifecycle() {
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
    sql(&mut a, "CREATE TABLE d.__mo_index_test(id INT)");
    sql(&mut a, "CREATE TABLE d.abmoxindexytest(id INT)");
    sql(&mut a, "CREATE TABLE d.__mo_account_lock(id INT)");
    sql(&mut b, "CREATE TABLE d.tenant_b(id INT)");
    let query = "SELECT table_catalog,table_name,table_type,engine FROM information_schema.tables WHERE table_schema='d' ORDER BY table_name";
    assert_eq!(
        sql(&mut sys, query).rows,
        vec![vec![
            text("def"),
            text("system_t"),
            text("BASE TABLE"),
            text("Tae")
        ]]
    );
    assert_eq!(
        sql(&mut a, query).rows,
        vec![
            vec![
                text("def"),
                text("tenant_a"),
                text("BASE TABLE"),
                text("Tae")
            ],
            vec![text("def"), text("v"), text("VIEW"), Cell::Null],
        ]
    );
    assert_eq!(
        sql(&mut b, query).rows,
        vec![vec![
            text("def"),
            text("tenant_b"),
            text("BASE TABLE"),
            text("Tae")
        ]]
    );
    assert_eq!(
        sql(&mut a, "SELECT table_type FROM information_schema.tables WHERE table_schema='information_schema' AND table_name='tables'").rows,
        vec![vec![text("SYSTEM VIEW")]]
    );
    assert_eq!(
        sql(&mut a, "SELECT relkind FROM mo_catalog.mo_tables WHERE reldatabase='information_schema' AND relname='tables'").rows,
        vec![vec![text("v")]]
    );
    assert!(
        a.execute("SELECT * FROM information_schema.tables", &[], false)
            .is_err()
    );
    assert!(
        a.execute(
            "SELECT create_time FROM information_schema.tables",
            &[],
            false
        )
        .is_err()
    );
    assert!(
        a.execute("DROP DATABASE information_schema", &[], false)
            .is_err()
    );
    assert!(
        a.execute("DROP VIEW information_schema.tables", &[], false)
            .is_err()
    );
    assert!(
        a.execute(
            "INSERT INTO information_schema.tables VALUES ('x')",
            &[],
            false
        )
        .is_err()
    );
    sql(&mut a, "DROP VIEW d.v");
    assert_eq!(sql(&mut a, query).rows.len(), 1);
    drop((sys, a, b));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut a = fixture
        .engine
        .as_ref()
        .unwrap()
        .session_for_tenant(1)
        .unwrap();
    assert_eq!(sql(&mut a, query).rows.len(), 1);
}

#[test]
fn system_view_read_does_not_require_catalog_privilege_or_persist_virtual_grants() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE ROLE limited",
        "CREATE USER reader IDENTIFIED BY 'synthetic' DEFAULT ROLE limited",
        "CREATE DATABASE d",
        "CREATE TABLE d.t(id INT)",
    ] {
        sql(&mut admin, statement);
    }
    let identity = engine
        .internal_account_user("sys", "reader", Some("limited"))
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(identity).unwrap();
    assert!(
        user.execute("SELECT relname FROM mo_catalog.mo_tables", &[], false)
            .is_err()
    );
    let query = "SELECT table_name FROM information_schema.tables WHERE table_schema='d'";
    assert_eq!(sql(&mut user, query).rows, vec![vec![text("t")]]);
    for grant in [
        "GRANT SELECT ON TABLE information_schema.tables TO limited",
        "GRANT SELECT ON VIEW information_schema.tables TO limited",
        "GRANT SELECT ON TABLE information_schema.* TO limited",
        "GRANT OWNERSHIP ON DATABASE information_schema TO limited",
        "GRANT OWNERSHIP ON TABLE information_schema.tables TO limited",
        "GRANT CREATE TABLE ON DATABASE information_schema TO limited",
    ] {
        let error = admin.execute(grant, &[], false).unwrap_err();
        assert_eq!(error.code, 1235, "{grant}: {error:?}");
        assert_eq!(
            error.message, "virtual information schema grants are not implemented",
            "{grant}"
        );
    }
    sql(
        &mut admin,
        "CREATE VIEW d.catalog_v AS SELECT table_name FROM information_schema.tables WHERE table_schema='d'",
    );
    sql(&mut admin, "GRANT SELECT ON VIEW d.catalog_v TO limited");
    assert_eq!(
        sql(
            &mut user,
            "SELECT table_name FROM d.catalog_v ORDER BY table_name"
        )
        .rows,
        vec![vec![text("catalog_v")], vec![text("t")]]
    );
    drop((admin, user));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    let identity = engine
        .internal_account_user("sys", "reader", Some("limited"))
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(identity).unwrap();
    assert_eq!(sql(&mut user, query).rows.len(), 2);
    assert_eq!(
        sql(
            &mut user,
            "SELECT table_name FROM d.catalog_v ORDER BY table_name"
        )
        .rows,
        vec![vec![text("catalog_v")], vec![text("t")]]
    );
    let mut admin = engine.session();
    sql(&mut admin, "DROP USER reader");
    assert!(user.execute(query, &[], false).is_err());
}

#[test]
fn legacy_physical_information_schema_keeps_its_data_and_permissions() {
    const DBS: TableDefinition<&str, u8> = TableDefinition::new("databases_v1");
    const CATALOG: TableDefinition<&str, &[u8]> = TableDefinition::new("catalog_v1");
    let mut fixture = Fixture::new();
    let mut admin = fixture.session();
    for statement in [
        "CREATE TABLE default.legacy(secret INT)",
        "CREATE ROLE limited",
        "CREATE USER reader IDENTIFIED BY 'synthetic' DEFAULT ROLE limited",
    ] {
        sql(&mut admin, statement);
    }
    drop(admin);
    fixture.engine.take();
    // Represent the database and table that an older reader could create before
    // the virtual namespace existed, retaining the original serialized schema.
    let db = Database::open(fixture.path.join("mors.redb")).unwrap();
    let tx = db.begin_write().unwrap();
    let schema = {
        let catalog = tx.open_table(CATALOG).unwrap();
        catalog
            .get("default.legacy")
            .unwrap()
            .unwrap()
            .value()
            .to_vec()
    };
    tx.open_table(DBS)
        .unwrap()
        .insert("information_schema", 1)
        .unwrap();
    tx.open_table(CATALOG)
        .unwrap()
        .insert("information_schema.tables", schema.as_slice())
        .unwrap();
    tx.commit().unwrap();
    drop(db);
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    let identity = engine
        .internal_account_user("sys", "reader", Some("limited"))
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(identity).unwrap();
    assert!(
        user.execute("SELECT secret FROM information_schema.tables", &[], false)
            .is_err()
    );
    sql(
        &mut admin,
        "INSERT INTO information_schema.tables VALUES (7)",
    );
    sql(
        &mut admin,
        "GRANT SELECT ON TABLE information_schema.tables TO limited",
    );
    assert_eq!(
        sql(&mut user, "SELECT secret FROM information_schema.tables").rows,
        vec![vec![Cell::Int(7)]]
    );
    drop((admin, user));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    let identity = engine
        .internal_account_user("sys", "reader", Some("limited"))
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(identity).unwrap();
    assert_eq!(
        sql(&mut user, "SELECT secret FROM information_schema.tables").rows,
        vec![vec![Cell::Int(7)]]
    );
}

#[test]
fn orphaned_persisted_views_and_grants_cannot_shadow_the_virtual_namespace() {
    const CATALOG: TableDefinition<&str, &[u8]> = TableDefinition::new("catalog_v1");
    const DEFINITIONS: TableDefinition<&str, &[u8]> = TableDefinition::new("view_definitions_v1");
    const GRANTS: TableDefinition<&str, u8> = TableDefinition::new("view_select_grants_v1");
    for definition in [true, false] {
        let mut fixture = Fixture::new();
        let mut admin = fixture.session();
        for statement in [
            "CREATE TABLE default.source(id INT)",
            "CREATE VIEW default.stored_v AS SELECT id FROM default.source",
            "CREATE ROLE limited",
            "GRANT SELECT ON VIEW default.* TO limited",
        ] {
            sql(&mut admin, statement);
        }
        drop(admin);
        fixture.engine.take();
        let db = Database::open(fixture.path.join("mors.redb")).unwrap();
        let tx = db.begin_write().unwrap();
        if definition {
            let schema = {
                let catalog = tx.open_table(CATALOG).unwrap();
                catalog
                    .get("default.stored_v")
                    .unwrap()
                    .unwrap()
                    .value()
                    .to_vec()
            };
            let source = {
                let definitions = tx.open_table(DEFINITIONS).unwrap();
                definitions
                    .get("default.stored_v")
                    .unwrap()
                    .unwrap()
                    .value()
                    .to_vec()
            };
            tx.open_table(CATALOG)
                .unwrap()
                .insert("information_schema.tables", schema.as_slice())
                .unwrap();
            tx.open_table(DEFINITIONS)
                .unwrap()
                .insert("information_schema.tables", source.as_slice())
                .unwrap();
        } else {
            let (key, marker) = {
                let grants = tx.open_table(GRANTS).unwrap();
                let (key, marker) = grants.iter().unwrap().next().unwrap().unwrap();
                (key.value().to_owned(), marker.value())
            };
            let role = key.strip_prefix("default.*/").unwrap();
            tx.open_table(GRANTS)
                .unwrap()
                .insert(format!("information_schema.*/{role}").as_str(), marker)
                .unwrap();
        }
        tx.commit().unwrap();
        drop(db);
        assert!(Engine::open(&fixture.path).is_err());
    }
}

#[test]
fn orphaned_physical_relation_in_the_virtual_namespace_is_not_projected() {
    const CATALOG: TableDefinition<&str, &[u8]> = TableDefinition::new("catalog_v1");
    let mut fixture = Fixture::new();
    let mut admin = fixture.session();
    sql(&mut admin, "CREATE TABLE default.source(id INT)");
    drop(admin);
    fixture.engine.take();
    let db = Database::open(fixture.path.join("mors.redb")).unwrap();
    let tx = db.begin_write().unwrap();
    let schema = {
        let catalog = tx.open_table(CATALOG).unwrap();
        catalog
            .get("default.source")
            .unwrap()
            .unwrap()
            .value()
            .to_vec()
    };
    tx.open_table(CATALOG)
        .unwrap()
        .insert("information_schema.hidden", schema.as_slice())
        .unwrap();
    tx.commit().unwrap();
    drop(db);
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    assert!(
        session
            .execute(
                "SELECT table_name FROM information_schema.tables",
                &[],
                false
            )
            .is_err()
    );
    assert!(
        session
            .execute("SELECT relname FROM mo_catalog.mo_tables", &[], false)
            .is_err()
    );
}
