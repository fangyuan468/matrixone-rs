mod common;
#[cfg(feature = "rocks-sql")]
#[path = "common/physical.rs"]
#[allow(dead_code)]
mod physical;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};
#[cfg(not(feature = "rocks-sql"))]
use redb::{Database, TableDefinition};

#[cfg(not(feature = "rocks-sql"))]
const FORMAT: TableDefinition<&str, u64> = TableDefinition::new("format");
#[cfg(not(feature = "rocks-sql"))]
const OWNERS: TableDefinition<&str, u8> = TableDefinition::new("object_owners_v1");

fn text(value: &str) -> Cell {
    Cell::Text(value.to_owned())
}

fn role_id(session: &mut mors_kernel::engine::Session, name: &str) -> u64 {
    let rows = sql(
        session,
        &format!("SELECT role_id FROM mo_catalog.mo_role WHERE role_name='{name}'"),
    )
    .rows;
    assert_eq!(rows.len(), 1);
    match &rows[0][0] {
        Cell::Int(id) => u64::try_from(id - 2).unwrap(),
        _ => panic!("persistent role ID must be an integer"),
    }
}

#[test]
fn membership_and_inheritance_readback_follows_transactions_and_lifecycles() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    let mut observer = engine.session();
    for statement in [
        "CREATE ROLE r,s,t",
        "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
        "GRANT s TO r WITH GRANT OPTION",
        "GRANT t TO u",
    ] {
        sql(&mut admin, statement);
    }

    let user_query = "SELECT u.user_name,r.role_name,g.with_grant_option,g.granted_time FROM mo_catalog.mo_user_grant g JOIN mo_catalog.mo_role r ON g.role_id=r.role_id JOIN mo_catalog.mo_user u ON g.user_id=u.user_id WHERE u.user_name='u' ORDER BY r.role_name";
    let initial_user_rows = vec![
        vec![text("u"), text("public"), Cell::Int(1), Cell::Null],
        vec![text("u"), text("r"), Cell::Int(1), Cell::Null],
        vec![text("u"), text("t"), Cell::Int(0), Cell::Null],
    ];
    assert_eq!(sql(&mut admin, user_query).rows, initial_user_rows);
    let role_query = "SELECT granted.role_name,grantee.role_name,g.with_grant_option,g.operation_role_id,g.operation_user_id,g.granted_time FROM mo_catalog.mo_role_grant g JOIN mo_catalog.mo_role granted ON g.granted_id=granted.role_id JOIN mo_catalog.mo_role grantee ON g.grantee_id=grantee.role_id ORDER BY granted.role_name,grantee.role_name";
    assert_eq!(
        sql(&mut admin, role_query).rows,
        vec![vec![
            text("s"),
            text("r"),
            Cell::Int(1),
            Cell::Null,
            Cell::Null,
            Cell::Null,
        ]]
    );

    sql(&mut admin, "GRANT s TO u WITH GRANT OPTION");
    sql(&mut admin, "REVOKE t FROM u");
    sql(&mut admin, "REVOKE s FROM r");
    let changed_user_rows = vec![
        vec![text("u"), text("public"), Cell::Int(1), Cell::Null],
        vec![text("u"), text("r"), Cell::Int(1), Cell::Null],
        vec![text("u"), text("s"), Cell::Int(1), Cell::Null],
    ];
    assert_eq!(sql(&mut admin, user_query).rows, changed_user_rows);
    assert_eq!(sql(&mut admin, role_query).rows.len(), 0);
    assert_eq!(sql(&mut observer, user_query).rows, changed_user_rows);
    assert_eq!(sql(&mut observer, role_query).rows.len(), 0);
    sql(&mut admin, "REVOKE r FROM u");
    assert_eq!(
        sql(&mut admin, user_query).rows,
        vec![
            vec![text("u"), text("public"), Cell::Int(1), Cell::Null],
            vec![text("u"), text("s"), Cell::Int(1), Cell::Null],
        ]
    );
    sql(&mut admin, "GRANT r TO u WITH GRANT OPTION");
    assert_eq!(sql(&mut admin, user_query).rows, changed_user_rows);

    drop((admin, observer));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut admin = fixture.session();
    assert_eq!(sql(&mut admin, user_query).rows, changed_user_rows);
    sql(&mut admin, "DROP ROLE s");
    sql(&mut admin, "DROP ROLE t");
    assert_eq!(
        sql(&mut admin, user_query).rows,
        vec![
            vec![text("u"), text("public"), Cell::Int(1), Cell::Null],
            vec![text("u"), text("r"), Cell::Int(1), Cell::Null],
        ]
    );
    assert_eq!(sql(&mut admin, role_query).rows.len(), 0);
    sql(&mut admin, "DROP USER u");
    assert_eq!(sql(&mut admin, user_query).rows.len(), 0);
}

#[test]
fn privilege_readback_uses_mo_ids_levels_and_physical_creators() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE ROLE r",
        "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
        "GRANT CREATE DATABASE ON ACCOUNT * TO r",
        "CREATE DATABASE unmanaged",
        "CREATE TABLE unmanaged.t(id INT)",
    ] {
        sql(&mut admin, statement);
    }
    let identity = engine
        .internal_account_user("sys", "u", None)
        .unwrap()
        .unwrap()
        .session;
    let mut creator = engine.session_for_user(identity).unwrap();
    sql(&mut creator, "CREATE DATABASE d");
    sql(&mut admin, "GRANT CREATE TABLE ON DATABASE d TO r");
    sql(&mut admin, "GRANT CREATE VIEW ON DATABASE d TO r");
    sql(&mut creator, "CREATE TABLE d.t(id INT)");
    sql(&mut creator, "CREATE VIEW d.v AS SELECT id FROM d.t");
    for statement in [
        "GRANT CREATE USER ON ACCOUNT * TO r WITH GRANT OPTION",
        "GRANT CONNECT ON ACCOUNT * TO r",
        "GRANT CREATE TABLE ON DATABASE d TO r WITH GRANT OPTION",
        "GRANT SHOW TABLES ON DATABASE d TO r",
        "GRANT SELECT,INSERT,UPDATE,DELETE,TRUNCATE ON TABLE d.t TO r WITH GRANT OPTION",
        "GRANT ALL ON TABLE d.t TO r WITH GRANT OPTION",
        "GRANT SELECT ON TABLE d.* TO r WITH GRANT OPTION",
        "GRANT SELECT ON TABLE *.* TO r",
        "GRANT SELECT ON VIEW d.v TO r WITH GRANT OPTION",
    ] {
        sql(&mut admin, statement);
    }

    let owner_query = "SELECT d.datname,r.role_name,d.creator FROM mo_catalog.mo_database d LEFT JOIN mo_catalog.mo_role r ON d.owner=r.role_id WHERE d.datname IN ('d','unmanaged') ORDER BY d.datname";
    assert_eq!(
        sql(&mut admin, owner_query).rows,
        vec![
            vec![text("d"), text("r"), Cell::Null],
            vec![text("unmanaged"), Cell::Null, Cell::Null],
        ]
    );
    let relation_owner_query = "SELECT t.relname,r.role_name,t.creator FROM mo_catalog.mo_tables t LEFT JOIN mo_catalog.mo_role r ON t.owner=r.role_id WHERE t.reldatabase IN ('d','unmanaged') ORDER BY t.reldatabase,t.relname";
    assert_eq!(
        sql(&mut admin, relation_owner_query).rows,
        vec![
            vec![text("t"), text("r"), Cell::Null],
            vec![text("v"), text("r"), Cell::Null],
            vec![text("t"), Cell::Null, Cell::Null],
        ]
    );

    let account_query = "SELECT rp.privilege_id,rp.privilege_name,rp.obj_id,rp.privilege_level,rp.with_grant_option,rp.operation_user_id,rp.granted_time FROM mo_catalog.mo_role_privs rp JOIN mo_catalog.mo_role r ON rp.role_id=r.role_id WHERE r.role_name='r' AND rp.obj_type='account' ORDER BY rp.privilege_id";
    assert_eq!(
        sql(&mut admin, account_query).rows,
        vec![
            vec![
                Cell::Int(3),
                text("create user"),
                Cell::UInt(0),
                text("*"),
                Cell::Int(1),
                Cell::Null,
                Cell::Null
            ],
            vec![
                Cell::Int(9),
                text("create database"),
                Cell::UInt(0),
                text("*"),
                Cell::Int(0),
                Cell::Null,
                Cell::Null
            ],
            vec![
                Cell::Int(12),
                text("connect"),
                Cell::UInt(0),
                text("*"),
                Cell::Int(0),
                Cell::Null,
                Cell::Null
            ],
        ]
    );
    let database_query = "SELECT rp.privilege_id,rp.obj_type,rp.privilege_level,rp.with_grant_option FROM mo_catalog.mo_role_privs rp JOIN mo_catalog.mo_role r ON rp.role_id=r.role_id JOIN mo_catalog.mo_database d ON rp.obj_id=d.dat_id WHERE r.role_name='r' AND d.datname='d' AND rp.obj_type='database' ORDER BY rp.privilege_id";
    assert_eq!(
        sql(&mut admin, database_query).rows,
        vec![
            vec![Cell::Int(18), text("database"), text("d"), Cell::Int(0)],
            vec![Cell::Int(20), text("database"), text("d"), Cell::Int(1)],
            vec![Cell::Int(21), text("database"), text("d"), Cell::Int(0)],
            vec![Cell::Int(29), text("database"), text("d"), Cell::Int(0)],
        ]
    );
    let table_query = "SELECT rp.privilege_id,rp.privilege_level,rp.with_grant_option FROM mo_catalog.mo_role_privs rp JOIN mo_catalog.mo_role r ON rp.role_id=r.role_id JOIN mo_catalog.mo_tables t ON rp.obj_id=t.rel_logical_id WHERE r.role_name='r' AND t.reldatabase='d' AND t.relname='t' AND rp.obj_type='table' AND rp.privilege_level='d.t' ORDER BY rp.privilege_id";
    assert_eq!(
        sql(&mut admin, table_query).rows,
        vec![
            vec![Cell::Int(30), text("d.t"), Cell::Int(1)],
            vec![Cell::Int(31), text("d.t"), Cell::Int(1)],
            vec![Cell::Int(32), text("d.t"), Cell::Int(1)],
            vec![Cell::Int(33), text("d.t"), Cell::Int(1)],
            vec![Cell::Int(34), text("d.t"), Cell::Int(1)],
            vec![Cell::Int(37), text("d.t"), Cell::Int(1)],
            vec![Cell::Int(38), text("d.t"), Cell::Int(0)],
        ]
    );
    let view_query = "SELECT rp.privilege_id,rp.privilege_level,rp.with_grant_option FROM mo_catalog.mo_role_privs rp JOIN mo_catalog.mo_role r ON rp.role_id=r.role_id JOIN mo_catalog.mo_tables t ON rp.obj_id=t.rel_logical_id WHERE r.role_name='r' AND t.reldatabase='d' AND t.relname='v' AND rp.obj_type='view' ORDER BY rp.privilege_id";
    assert_eq!(
        sql(&mut admin, view_query).rows,
        vec![
            vec![Cell::Int(30), text("d.t"), Cell::Int(1)],
            vec![Cell::Int(38), text("d.t"), Cell::Int(0)],
        ]
    );
    let wildcard_query = "SELECT rp.obj_type,rp.obj_id,rp.privilege_level,rp.with_grant_option FROM mo_catalog.mo_role_privs rp JOIN mo_catalog.mo_role r ON rp.role_id=r.role_id JOIN mo_catalog.mo_database d ON rp.obj_id=d.dat_id WHERE r.role_name='r' AND d.datname='d' AND rp.obj_type='table' AND rp.privilege_id=30 AND rp.privilege_level='d.*'";
    let database_id = sql(
        &mut admin,
        "SELECT dat_id FROM mo_catalog.mo_database WHERE datname='d'",
    )
    .rows[0][0]
        .clone();
    assert_eq!(
        sql(&mut admin, wildcard_query).rows,
        vec![vec![text("table"), database_id, text("d.*"), Cell::Int(1)]]
    );
    assert_eq!(
        sql(&mut admin, "SELECT obj_id,privilege_level,with_grant_option FROM mo_catalog.mo_role_privs WHERE role_name='r' AND obj_type='table' AND privilege_id=30 AND privilege_level='*.*'").rows,
        vec![vec![Cell::UInt(0), text("*.*"), Cell::Int(0)]]
    );
    assert_eq!(
        sql(&mut admin, "SELECT privilege_id,with_grant_option FROM mo_catalog.mo_role_privs WHERE role_id=0 AND privilege_id IN (0,8,42) ORDER BY privilege_id").rows,
        vec![vec![Cell::Int(0), Cell::Int(0)], vec![Cell::Int(42), Cell::Int(0)]]
    );

    sql(&mut creator, "BEGIN");
    sql(&mut creator, "CREATE TABLE d.tx(id INT)");
    let transactional = "SELECT rp.privilege_id FROM mo_catalog.mo_role_privs rp JOIN mo_catalog.mo_tables t ON rp.obj_id=t.rel_logical_id WHERE rp.role_name='r' AND t.reldatabase='d' AND t.relname='tx' AND rp.privilege_id=38";
    let transactional_owner = "SELECT r.role_name FROM mo_catalog.mo_tables t JOIN mo_catalog.mo_role r ON t.owner=r.role_id WHERE t.reldatabase='d' AND t.relname='tx'";
    assert_eq!(sql(&mut creator, transactional).rows.len(), 1);
    assert_eq!(
        sql(&mut creator, transactional_owner).rows,
        vec![vec![text("r")]]
    );
    assert_eq!(sql(&mut admin, transactional).rows.len(), 0);
    assert_eq!(sql(&mut admin, transactional_owner).rows.len(), 0);
    sql(&mut creator, "ROLLBACK");
    assert_eq!(sql(&mut creator, transactional).rows.len(), 0);
    assert_eq!(sql(&mut creator, transactional_owner).rows.len(), 0);
    sql(
        &mut admin,
        "GRANT OWNERSHIP ON TABLE d.t TO r WITH GRANT OPTION",
    );
    assert_eq!(
        sql(&mut admin, "SELECT with_grant_option FROM mo_catalog.mo_role_privs WHERE role_name='r' AND obj_type='table' AND privilege_id=38 AND privilege_level='d.t'").rows,
        vec![vec![Cell::Int(1)]]
    );
    sql(&mut admin, "REVOKE OWNERSHIP ON TABLE d.t FROM r");
    assert_eq!(sql(&mut admin, "SELECT privilege_id FROM mo_catalog.mo_role_privs WHERE role_name='r' AND obj_type='table' AND privilege_id=38 AND privilege_level='d.t'").rows.len(), 0);
    assert_eq!(sql(&mut admin, owner_query).rows[0][1], text("r"));

    drop((admin, creator));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut admin = fixture.session();
    assert_eq!(sql(&mut admin, owner_query).rows[0][1], text("r"));
    sql(&mut admin, "DROP VIEW d.v");
    sql(&mut admin, "DROP TABLE d.t");
    assert_eq!(sql(&mut admin, "SELECT privilege_id FROM mo_catalog.mo_role_privs WHERE role_name='r' AND obj_type IN ('table','view') AND privilege_level='d.t'").rows.len(), 0);
    sql(&mut admin, "DROP ROLE r");
    assert_eq!(
        sql(
            &mut admin,
            "SELECT role_name FROM mo_catalog.mo_role_privs WHERE role_name='r'"
        )
        .rows
        .len(),
        0
    );
}

#[test]
fn tenant_builtins_and_memberships_are_scoped() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut system = engine.session();
    for account in ["a", "b"] {
        sql(
            &mut system,
            &format!("CREATE ACCOUNT {account} ADMIN_NAME admin IDENTIFIED BY 'synthetic'"),
        );
    }
    let tenant = engine
        .internal_account_admin("a", "admin")
        .unwrap()
        .unwrap()
        .tenant;
    let other_tenant = engine
        .internal_account_admin("b", "admin")
        .unwrap()
        .unwrap()
        .tenant;
    let mut admin = engine.session_for_tenant(tenant).unwrap();
    let mut other = engine.session_for_tenant(other_tenant).unwrap();
    for session in [&mut admin, &mut other] {
        sql(session, "CREATE ROLE r,s");
        sql(
            session,
            "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
        );
    }
    sql(&mut admin, "GRANT s TO r WITH GRANT OPTION");
    sql(&mut admin, "GRANT r TO u");

    let defaults = "SELECT r.role_name,g.with_grant_option FROM mo_catalog.mo_user_grant g JOIN mo_catalog.mo_role r ON g.role_id=r.role_id JOIN mo_catalog.mo_user u ON g.user_id=u.user_id WHERE u.user_name='u' ORDER BY r.role_name";
    assert_eq!(
        sql(&mut admin, defaults).rows,
        vec![
            vec![text("public"), Cell::Int(1)],
            vec![text("r"), Cell::Int(0)],
        ]
    );
    assert_eq!(
        sql(&mut other, defaults).rows,
        vec![
            vec![text("public"), Cell::Int(1)],
            vec![text("r"), Cell::Int(1)],
        ]
    );
    let admins = "SELECT r.role_id,r.role_name,g.with_grant_option FROM mo_catalog.mo_user_grant g JOIN mo_catalog.mo_role r ON g.role_id=r.role_id JOIN mo_catalog.mo_user u ON g.user_id=u.user_id WHERE u.user_name='admin' ORDER BY r.role_id";
    let expected_admins = vec![
        vec![Cell::Int(1), text("public"), Cell::Int(1)],
        vec![Cell::Int(2), text("accountadmin"), Cell::Int(1)],
    ];
    assert_eq!(sql(&mut admin, admins).rows, expected_admins);
    assert_eq!(sql(&mut other, admins).rows, expected_admins);
    let inheritance = "SELECT granted.role_name,grantee.role_name,g.with_grant_option FROM mo_catalog.mo_role_grant g JOIN mo_catalog.mo_role granted ON g.granted_id=granted.role_id JOIN mo_catalog.mo_role grantee ON g.grantee_id=grantee.role_id";
    assert_eq!(
        sql(&mut admin, inheritance).rows,
        vec![vec![text("s"), text("r"), Cell::Int(1)]]
    );
    assert_eq!(sql(&mut other, inheritance).rows.len(), 0);
    assert_eq!(
        sql(&mut admin, "SELECT privilege_id,with_grant_option FROM mo_catalog.mo_role_privs WHERE role_id=2 AND privilege_id IN (0,3,8,42) ORDER BY privilege_id").rows,
        vec![vec![Cell::Int(3), Cell::Int(1)]]
    );
    assert_eq!(sql(&mut system, inheritance).rows.len(), 0);
}

#[test]
fn moi_permission_reconcile_queries_read_current_facts() {
    let fixture = Fixture::new();
    let mut admin = fixture.session();
    for statement in [
        "CREATE ROLE moi_user_role,moi_role_db",
        "CREATE USER app IDENTIFIED BY 'synthetic' DEFAULT ROLE moi_user_role",
        "CREATE DATABASE d",
        "CREATE TABLE d.t(id INT)",
        "GRANT CONNECT ON ACCOUNT * TO moi_user_role",
        "GRANT SELECT ON TABLE d.* TO moi_role_db",
        "GRANT moi_user_role TO moi_role_db",
    ] {
        sql(&mut admin, statement);
    }
    let database_id = sql(
        &mut admin,
        "SELECT dat_id FROM mo_catalog.mo_database WHERE datname='d'",
    )
    .rows[0][0]
        .clone();
    let privileges = "SELECT role_name,obj_type,obj_id,LOWER(privilege_name) FROM mo_catalog.mo_role_privs WHERE privilege_name IS NOT NULL AND (role_name='moi_user_role' OR role_name LIKE 'moi_role_%') ORDER BY role_name,obj_type";
    assert_eq!(
        sql(&mut admin, privileges).rows,
        vec![
            vec![
                text("moi_role_db"),
                text("table"),
                database_id,
                text("select")
            ],
            vec![
                text("moi_user_role"),
                text("account"),
                Cell::UInt(0),
                text("connect")
            ],
        ]
    );
    let users = "SELECT r.role_name,u.user_name FROM mo_catalog.mo_user_grant ug JOIN mo_catalog.mo_role r ON r.role_id=ug.role_id JOIN mo_catalog.mo_user u ON u.user_id=ug.user_id WHERE u.user_name IS NOT NULL AND (r.role_name='moi_user_role' OR r.role_name LIKE 'moi_role_%')";
    assert_eq!(
        sql(&mut admin, users).rows,
        vec![vec![text("moi_user_role"), text("app")]]
    );
    let grants = "SELECT granted.role_name,grantee.role_name FROM mo_catalog.mo_role_grant rg JOIN mo_catalog.mo_role granted ON granted.role_id=rg.granted_id JOIN mo_catalog.mo_role grantee ON grantee.role_id=rg.grantee_id WHERE (granted.role_name='moi_user_role' OR granted.role_name LIKE 'moi_role_%') AND (grantee.role_name='moi_user_role' OR grantee.role_name LIKE 'moi_role_%')";
    assert_eq!(
        sql(&mut admin, grants).rows,
        vec![vec![text("moi_user_role"), text("moi_role_db")]]
    );
}

#[test]
fn moi_authorization_queries_join_physical_ids_and_creators() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE ROLE moi_role_7",
        "CREATE USER app IDENTIFIED BY 'synthetic' DEFAULT ROLE moi_role_7",
        "GRANT CREATE DATABASE ON ACCOUNT * TO moi_role_7",
    ] {
        sql(&mut admin, statement);
    }
    let identity = engine
        .internal_account_user("sys", "app", None)
        .unwrap()
        .unwrap()
        .session;
    let mut creator = engine.session_for_user(identity).unwrap();
    sql(&mut creator, "CREATE DATABASE d");
    sql(
        &mut admin,
        "GRANT CREATE TABLE ON DATABASE d TO moi_role_7 WITH GRANT OPTION",
    );
    sql(&mut creator, "CREATE TABLE d.t(id INT)");
    sql(
        &mut admin,
        "GRANT SELECT ON TABLE d.t TO moi_role_7 WITH GRANT OPTION",
    );
    for statement in [
        "CREATE TABLE catalog_database(database_id BIGINT,catalog_id BIGINT,database_name VARCHAR(20),source VARCHAR(20))",
        "CREATE TABLE catalog_table(table_id BIGINT,database_id BIGINT,catalog_id BIGINT,table_name VARCHAR(20),source VARCHAR(20))",
        "INSERT INTO catalog_database VALUES(11,1,'d','matrixone')",
        "INSERT INTO catalog_table VALUES(22,11,1,'t','matrixone')",
    ] {
        sql(&mut admin, statement);
    }

    let database_facts = r#"SELECT role_name,resource_id,with_grant_option,physical_owner FROM (
        SELECT DISTINCT 0 AS fact_kind,p.role_name,d.database_id AS resource_id,p.with_grant_option,false AS physical_owner
        FROM mo_catalog.mo_role_privs AS p
        JOIN mo_catalog.mo_database AS physical ON physical.dat_id=p.obj_id AND physical.account_id=current_account_id()
        JOIN catalog_database AS d ON d.database_name=physical.datname AND d.source='matrixone'
        WHERE p.role_name='moi_role_7' AND p.obj_type='database' AND LOWER(p.privilege_name)='create table'
        UNION ALL
        SELECT DISTINCT 1 AS fact_kind,owner_role.role_name,d.database_id AS resource_id,false AS with_grant_option,true AS physical_owner
        FROM mo_catalog.mo_database AS physical
        JOIN mo_catalog.mo_role AS owner_role ON owner_role.role_id=physical.owner
        JOIN catalog_database AS d ON d.database_name=physical.datname AND d.source='matrixone'
        WHERE physical.account_id=current_account_id() AND owner_role.role_name='moi_role_7'
    ) AS access_facts ORDER BY fact_kind,role_name,resource_id"#;
    assert_eq!(
        sql(&mut admin, database_facts).rows,
        vec![
            vec![
                text("moi_role_7"),
                Cell::Int(11),
                Cell::Int(1),
                Cell::Int(0)
            ],
            vec![
                text("moi_role_7"),
                Cell::Int(11),
                Cell::Int(0),
                Cell::Int(1)
            ],
        ]
    );

    let table_facts = r#"SELECT role_name,resource_id,with_grant_option,physical_owner FROM (
        SELECT DISTINCT 0 AS fact_kind,p.role_name,t.table_id AS resource_id,p.with_grant_option,false AS physical_owner
        FROM mo_catalog.mo_role_privs AS p
        LEFT JOIN mo_catalog.mo_tables AS physical ON physical.rel_logical_id=p.obj_id AND physical.account_id=current_account_id() AND p.privilege_level IN ('d.t','t')
        LEFT JOIN mo_catalog.mo_database AS physical_database ON physical_database.dat_id=p.obj_id AND physical_database.account_id=current_account_id() AND p.privilege_level IN ('d.*','*')
        JOIN catalog_database AS d ON d.database_name=COALESCE(physical.reldatabase,physical_database.datname) AND d.source='matrixone'
        JOIN catalog_table AS t ON t.database_id=d.database_id AND t.catalog_id=d.catalog_id AND (t.table_name=physical.relname OR physical_database.dat_id IS NOT NULL) AND t.source='matrixone'
        LEFT JOIN mo_catalog.mo_tables AS database_table ON database_table.reldatabase_id=physical_database.dat_id AND database_table.account_id=current_account_id() AND database_table.relname=t.table_name
        WHERE p.role_name='moi_role_7' AND p.obj_type='table' AND LOWER(p.privilege_name)='select'
          AND (physical.rel_logical_id IS NOT NULL OR physical_database.dat_type='subscription' OR database_table.rel_logical_id IS NOT NULL)
        UNION ALL
        SELECT DISTINCT 1 AS fact_kind,owner_role.role_name,t.table_id AS resource_id,false AS with_grant_option,true AS physical_owner
        FROM mo_catalog.mo_tables AS physical
        JOIN mo_catalog.mo_role AS owner_role ON owner_role.role_id=physical.owner
        JOIN catalog_database AS d ON d.database_name=physical.reldatabase AND d.source='matrixone'
        JOIN catalog_table AS t ON t.database_id=d.database_id AND t.catalog_id=d.catalog_id AND t.table_name=physical.relname AND t.source='matrixone'
        WHERE physical.account_id=current_account_id() AND owner_role.role_name='moi_role_7'
    ) AS access_facts ORDER BY fact_kind,role_name,resource_id"#;
    assert_eq!(
        sql(&mut admin, table_facts).rows,
        vec![
            vec![
                text("moi_role_7"),
                Cell::Int(22),
                Cell::Int(1),
                Cell::Int(0)
            ],
            vec![
                text("moi_role_7"),
                Cell::Int(22),
                Cell::Int(0),
                Cell::Int(1)
            ],
        ]
    );
}

#[test]
fn creator_only_and_corrupt_creator_metadata_have_explicit_lifecycles() {
    for corruption in ["valid", "old-format", "duplicate", "wildcard"] {
        let mut fixture = Fixture::new();
        let engine = fixture.engine.as_ref().unwrap();
        let mut admin = engine.session();
        for statement in [
            "CREATE ROLE r,s",
            "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
            "GRANT CREATE DATABASE ON ACCOUNT * TO r",
        ] {
            sql(&mut admin, statement);
        }
        let identity = engine
            .internal_account_user("sys", "u", None)
            .unwrap()
            .unwrap()
            .session;
        let mut creator = engine.session_for_user(identity).unwrap();
        sql(&mut creator, "CREATE DATABASE d");
        sql(&mut admin, "GRANT CREATE TABLE ON DATABASE d TO r");
        sql(&mut creator, "CREATE TABLE d.t(id INT)");
        sql(&mut admin, "REVOKE OWNERSHIP ON DATABASE d FROM r");
        sql(&mut admin, "REVOKE OWNERSHIP ON TABLE d.t FROM r");
        assert_eq!(sql(&mut admin, "SELECT role_name FROM mo_catalog.mo_role_privs WHERE role_name='r' AND privilege_id IN (29,38)").rows.len(), 0);
        assert_eq!(sql(&mut admin, "SELECT r.role_name FROM mo_catalog.mo_database d JOIN mo_catalog.mo_role r ON d.owner=r.role_id WHERE d.datname='d'").rows, vec![vec![text("r")]]);
        assert_eq!(sql(&mut admin, "SELECT r.role_name FROM mo_catalog.mo_tables t JOIN mo_catalog.mo_role r ON t.owner=r.role_id WHERE t.reldatabase='d' AND t.relname='t'").rows, vec![vec![text("r")]]);
        let r = role_id(&mut admin, "r");
        let s = role_id(&mut admin, "s");
        drop((admin, creator));
        fixture.engine.take();

        if corruption != "valid" {
            #[cfg(feature = "rocks-sql")]
            {
                let db = physical::open(&fixture.path);
                match corruption {
                    "old-format" => db
                        .put(physical::key("format", b"version"), 71u64.to_le_bytes())
                        .unwrap(),
                    "duplicate" => db
                        .put(
                            physical::key("object_owners_v1", format!("d.t/{s:016x}").as_bytes()),
                            [9u8],
                        )
                        .unwrap(),
                    "wildcard" => db
                        .put(
                            physical::key("object_owners_v1", format!("@d:*/{r:016x}").as_bytes()),
                            [9u8],
                        )
                        .unwrap(),
                    _ => unreachable!(),
                }
            }
            #[cfg(not(feature = "rocks-sql"))]
            {
                let db = Database::open(fixture.path.join("mors.redb")).unwrap();
                let tx = db.begin_write().unwrap();
                match corruption {
                    "old-format" => {
                        tx.open_table(FORMAT)
                            .unwrap()
                            .insert("version", 71)
                            .unwrap();
                    }
                    "duplicate" => {
                        tx.open_table(OWNERS)
                            .unwrap()
                            .insert(format!("d.t/{s:016x}").as_str(), 9)
                            .unwrap();
                    }
                    "wildcard" => {
                        tx.open_table(OWNERS)
                            .unwrap()
                            .insert(format!("@d:*/{r:016x}").as_str(), 9)
                            .unwrap();
                    }
                    _ => unreachable!(),
                }
                tx.commit().unwrap();
                drop(db);
            }
            assert!(Engine::open(&fixture.path).is_err(), "{corruption}");
        } else {
            fixture.engine = Some(Engine::open(&fixture.path).unwrap());
            let mut admin = fixture.session();
            assert_eq!(
                sql(
                    &mut admin,
                    "SELECT owner FROM mo_catalog.mo_database WHERE datname='d'"
                )
                .rows
                .len(),
                1
            );
        }
    }
}
