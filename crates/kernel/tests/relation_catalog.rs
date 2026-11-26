mod common;
#[cfg(feature = "rocks-sql")]
#[path = "common/physical.rs"]
#[allow(dead_code)]
mod physical;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};
use redb::ReadableDatabase;
#[cfg(not(feature = "rocks-sql"))]
use redb::ReadableTable;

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
            vec![Cell::Int(0), text("mo_columns")],
            vec![Cell::Int(0), text("mo_database")],
            vec![Cell::Int(0), text("mo_tables")],
            vec![Cell::Int(1), text("mo_indexes")],
            vec![Cell::Int(1), text("mo_pubs")],
            vec![Cell::Int(1), text("mo_role")],
            vec![Cell::Int(1), text("mo_role_grant")],
            vec![Cell::Int(1), text("mo_role_privs")],
            vec![Cell::Int(1), text("mo_role_rule")],
            vec![Cell::Int(1), text("mo_subs")],
            vec![Cell::Int(1), text("mo_user")],
            vec![Cell::Int(1), text("mo_user_grant")],
        ]
    );
    let wildcard = sql(&mut sys, "SELECT * FROM mo_catalog.mo_tables");
    assert_eq!(wildcard.columns.len(), 19);
    assert!(wildcard.rows.iter().all(|row| row.len() == 19));
    assert_eq!(
        sql(
            &mut sys,
            "SELECT rel_id FROM mo_catalog.mo_tables WHERE reldatabase='d' AND relname='system_t'"
        )
        .rows
        .len(),
        1
    );
    assert_eq!(
        sql(&mut sys, "SELECT attname FROM mo_catalog.mo_columns WHERE att_database='d' AND att_relname='system_t' AND att_is_hidden=0")
            .rows,
        vec![vec![Cell::Text("id".into())]]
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

    let wildcard = sql(
        &mut sys,
        "SELECT * FROM mo_catalog.mo_indexes WHERE name='PRIMARY' AND column_name='id'",
    );
    assert_eq!(
        wildcard
            .columns
            .iter()
            .map(|column| (column.name.as_str(), column.kind.as_str()))
            .collect::<Vec<_>>(),
        vec![
            ("id", "uint64"),
            ("table_id", "uint64"),
            ("database_id", "uint64"),
            ("name", "varchar"),
            ("type", "varchar"),
            ("algo", "varchar"),
            ("algo_table_type", "varchar"),
            ("algo_params", "varchar"),
            ("is_visible", "int8"),
            ("hidden", "int8"),
            ("comment", "varchar"),
            ("column_name", "varchar"),
            ("ordinal_position", "uint32"),
            ("options", "text"),
            ("index_table_name", "varchar"),
        ]
    );
    assert_eq!(wildcard.rows.len(), 1);
    let row = &wildcard.rows[0];
    assert!(
        row[..3]
            .iter()
            .all(|value| matches!(value, Cell::UInt(id) if *id > 100))
    );
    assert_eq!(
        row[3..],
        [
            text("PRIMARY"),
            text("PRIMARY"),
            text(""),
            text(""),
            text(""),
            Cell::Int(1),
            Cell::Int(0),
            text(""),
            text("id"),
            Cell::Int(1),
            Cell::Null,
            Cell::Null,
        ]
    );
    assert!(
        sql(
            &mut tenant,
            "SELECT * FROM mo_catalog.mo_indexes WHERE name='PRIMARY' AND column_name='id'"
        )
        .rows
        .is_empty()
    );
    assert!(
        sys.execute("DELETE FROM mo_catalog.mo_indexes", &[], false)
            .is_err()
    );
}

#[test]
fn information_columns_projects_mo_metadata_in_the_current_account() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    engine.create_tenant_namespace(1).unwrap();
    let mut sys = engine.session();
    let mut tenant = engine.session_for_tenant(1).unwrap();
    for session in [&mut sys, &mut tenant] {
        sql(session, "CREATE DATABASE d");
    }
    sql(
        &mut sys,
        "CREATE TABLE d.t(id VARCHAR(20) PRIMARY KEY COMMENT 'identifier', u INT UNIQUE, amount DECIMAL(10,2) DEFAULT 1.25, created DATETIME(3), note VARCHAR(8) DEFAULT 'x')",
    );
    sql(&mut sys, "CREATE TABLE d.hidden(v INT)");
    sql(
        &mut sys,
        "CREATE TABLE d.composite(a INT, b INT, PRIMARY KEY(a,b))",
    );
    sql(&mut sys, "CREATE VIEW d.v AS SELECT id FROM d.t");
    sql(&mut tenant, "CREATE TABLE d.t(tenant_id BIGINT)");

    let text = |value: &str| Cell::Text(value.into());
    let reply = sql(
        &mut sys,
        "SELECT * FROM information_schema.columns WHERE table_schema='d' AND table_name='t' ORDER BY ordinal_position",
    );
    assert_eq!(
        reply
            .columns
            .iter()
            .map(|column| column.name.as_str())
            .collect::<Vec<_>>(),
        vec![
            "table_catalog",
            "table_schema",
            "table_name",
            "column_name",
            "ordinal_position",
            "column_default",
            "is_nullable",
            "data_type",
            "character_maximum_length",
            "character_octet_length",
            "numeric_precision",
            "numeric_scale",
            "datetime_precision",
            "character_set_name",
            "collation_name",
            "column_type",
            "column_key",
            "extra",
            "privileges",
            "column_comment",
            "generation_expression",
            "srs_id",
        ]
    );
    assert_eq!(reply.rows.len(), 5);
    let persisted_id_row = vec![
        text("def"),
        text("d"),
        text("t"),
        text("id"),
        Cell::Int(1),
        Cell::Null,
        text("NO"),
        text("VARCHAR"),
        Cell::Int(20),
        Cell::Int(480),
        Cell::Null,
        Cell::Null,
        Cell::Null,
        text("utf8"),
        text("utf8_bin"),
        text("VARCHAR(20)"),
        text("PRI"),
        text(""),
        text("select,insert,update,references"),
        text("identifier"),
        text(""),
        Cell::Null,
    ];
    assert_eq!(reply.rows[0], persisted_id_row);
    assert_eq!(reply.rows[1][7], text("INT"));
    assert_eq!(reply.rows[1][15], text("INT(32)"));
    assert_eq!(reply.rows[1][16], text("UNI"));
    assert_eq!(reply.rows[2][5], text("1.25"));
    assert_eq!(reply.rows[2][10], Cell::Int(10));
    assert_eq!(reply.rows[2][11], Cell::Int(2));
    assert_eq!(reply.rows[2][15], text("DECIMAL(10,2)"));
    assert_eq!(reply.rows[3][12], Cell::Int(3));
    assert_eq!(reply.rows[3][15], text("DATETIME(3)"));
    assert_eq!(reply.rows[4][5], text("'x'"));
    assert_eq!(reply.rows[4][8], Cell::Int(8));
    assert_eq!(reply.rows[4][9], Cell::Int(192));

    let hidden = sql(
        &mut sys,
        "SELECT column_name,ordinal_position,data_type,column_type,column_key,extra,is_nullable FROM information_schema.columns WHERE table_schema='d' AND table_name='hidden' ORDER BY ordinal_position",
    );
    assert_eq!(
        hidden.rows,
        vec![
            vec![
                text("v"),
                Cell::Int(1),
                text("INT"),
                text("INT(32)"),
                text(""),
                text(""),
                text("YES"),
            ],
            vec![
                text("__mo_fake_pk_col"),
                Cell::Int(2),
                text("BIGINT UNSIGNED"),
                text("BIGINT UNSIGNED(64)"),
                text("PRI"),
                text("auto_increment"),
                text("NO"),
            ],
        ]
    );
    assert_eq!(
        sql(
            &mut sys,
            "SELECT column_name,ordinal_position,data_type,column_type,column_key,extra,is_nullable FROM information_schema.columns WHERE table_schema='d' AND table_name='composite' AND column_name='__mo_cpkey_col'",
        )
        .rows,
        vec![vec![
            text("__mo_cpkey_col"),
            Cell::Int(3),
            text("VARCHAR"),
            text("VARCHAR(65535)"),
            text("PRI"),
            text(""),
            text("NO"),
        ]]
    );
    assert_eq!(
        sql(
            &mut sys,
            "SELECT column_name FROM information_schema.columns WHERE table_schema='d' AND table_name='v'",
        )
        .rows,
        vec![vec![text("id")]]
    );
    assert_eq!(
        sql(
            &mut tenant,
            "SELECT column_name FROM information_schema.columns WHERE table_schema='d' AND table_name='t' ORDER BY ordinal_position",
        )
        .rows,
        vec![vec![text("tenant_id")], vec![text("__mo_fake_pk_col")]]
    );
    assert!(
        sql(
            &mut tenant,
            "SELECT column_name FROM information_schema.columns WHERE table_schema='d' AND table_name='hidden'",
        )
        .rows
        .is_empty()
    );

    sql(&mut tenant, "BEGIN");
    sql(&mut tenant, "CREATE TABLE d.tx(id INT)");
    assert_eq!(
        sql(
            &mut tenant,
            "SELECT count(*) FROM information_schema.columns WHERE table_schema='d' AND table_name='tx'",
        )
        .rows,
        vec![vec![Cell::Int(2)]]
    );
    sql(&mut tenant, "ROLLBACK");
    assert_eq!(
        sql(
            &mut tenant,
            "SELECT count(*) FROM information_schema.columns WHERE table_schema='d' AND table_name='tx'",
        )
        .rows,
        vec![vec![Cell::Int(0)]]
    );

    drop((sys, tenant));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut sys = fixture.session();
    assert_eq!(
        sql(
            &mut sys,
            "SELECT * FROM information_schema.columns WHERE table_schema='d' AND table_name='t' AND column_name='id'",
        )
        .rows,
        vec![persisted_id_row]
    );
}

#[test]
fn persistent_ids_join_catalogs_and_filter_statistics_by_account() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    engine.create_tenant_namespace(1).unwrap();
    let mut sys = engine.session();
    let mut tenant = engine.session_for_tenant(1).unwrap();
    for session in [&mut sys, &mut tenant] {
        sql(session, "CREATE DATABASE d");
    }
    sql(
        &mut sys,
        "CREATE TABLE d.t(id INT PRIMARY KEY, value INT, note VARCHAR(10), UNIQUE KEY u(value))",
    );
    sql(&mut sys, "CREATE INDEX idx_note ON d.t(note)");
    sql(&mut tenant, "CREATE TABLE d.t(tenant_id INT PRIMARY KEY)");

    let identity_query = "SELECT idx.table_id,idx.database_id,tbl.rel_id,tbl.reldatabase_id,idx.id FROM mo_catalog.mo_indexes idx JOIN mo_catalog.mo_tables tbl ON idx.table_id=tbl.rel_id WHERE tbl.reldatabase='d' AND tbl.relname='t' AND idx.name='PRIMARY' AND idx.column_name='id'";
    let identity = sql(&mut sys, identity_query).rows;
    assert_eq!(identity.len(), 1);
    let row = &identity[0];
    let (Cell::UInt(table_id), Cell::UInt(database_id), Cell::UInt(primary_id)) =
        (&row[0], &row[1], &row[4])
    else {
        panic!("numeric object IDs must be unsigned integers: {row:?}");
    };
    let (table_id, database_id, primary_id) = (*table_id, *database_id, *primary_id);
    assert!(table_id > 100 && database_id > 100 && primary_id > 100);
    assert_eq!(row[0], row[2]);
    assert_eq!(row[1], row[3]);

    let index_rows = sql(
        &mut sys,
        &format!("SELECT id FROM mo_catalog.mo_indexes WHERE table_id={table_id}"),
    )
    .rows;
    let index_ids = index_rows
        .iter()
        .map(|row| match &row[0] {
            Cell::UInt(id) => *id,
            _ => panic!("numeric index ID expected"),
        })
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(index_ids.len(), 3);

    let column_join = "SELECT col.attname,col.attnotnull FROM mo_catalog.mo_indexes idx JOIN mo_catalog.mo_tables tbl ON idx.table_id=tbl.rel_id JOIN mo_catalog.mo_columns col ON idx.table_id=col.att_relname_id AND idx.column_name=col.attname AND col.account_id=tbl.account_id AND col.att_database=tbl.reldatabase AND col.att_relname=tbl.relname WHERE tbl.account_id=0 AND tbl.reldatabase='d' AND tbl.relname='t' AND idx.name='PRIMARY'";
    assert_eq!(
        sql(&mut sys, column_join).rows,
        vec![vec![Cell::Text("id".into()), Cell::Int(1)]]
    );
    let statistics = "SELECT non_unique,seq_in_index,column_name,nullable,index_type,index_comment,is_visible FROM information_schema.statistics WHERE table_schema='d' AND table_name='t' AND index_name='idx_note'";
    assert_eq!(
        sql(&mut sys, statistics).rows,
        vec![vec![
            Cell::Int(1),
            Cell::Int(1),
            Cell::Text("note".into()),
            Cell::Text("YES".into()),
            Cell::Text(String::new()),
            Cell::Text(String::new()),
            Cell::Text("YES".into()),
        ]]
    );
    assert_eq!(
        sql(&mut sys, &format!("SELECT count(*) FROM mo_catalog.mo_indexes WHERE table_id={table_id} AND name='idx_note'")).rows,
        vec![vec![Cell::Int(2)]]
    );
    assert_eq!(
        sql(&mut sys, "SELECT count(*) FROM information_schema.statistics WHERE table_schema='d' AND table_name='t'").rows,
        vec![vec![Cell::Int(3)]]
    );
    assert_eq!(
        sql(&mut tenant, "SELECT column_name FROM information_schema.statistics WHERE table_schema='d' AND table_name='t'").rows,
        vec![vec![Cell::Text("tenant_id".into())]]
    );

    sql(&mut sys, "BEGIN");
    sql(&mut sys, "CREATE TABLE d.tx(id INT PRIMARY KEY)");
    assert_eq!(
        sql(&mut sys, "SELECT count(*) FROM mo_catalog.mo_indexes idx JOIN mo_catalog.mo_tables tbl ON idx.table_id=tbl.rel_id WHERE tbl.relname='tx'").rows,
        vec![vec![Cell::Int(1)]]
    );
    sql(&mut sys, "ROLLBACK");
    assert!(
        sql(
            &mut sys,
            "SELECT rel_id FROM mo_catalog.mo_tables WHERE relname='tx'"
        )
        .rows
        .is_empty()
    );

    drop((sys, tenant));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut sys = fixture.session();
    assert_eq!(sql(&mut sys, identity_query).rows, identity);

    sql(&mut sys, "DROP TABLE d.t");
    sql(&mut sys, "CREATE TABLE d.t(id INT PRIMARY KEY)");
    let recreated = sql(
        &mut sys,
        "SELECT rel_id FROM mo_catalog.mo_tables WHERE account_id=0 AND reldatabase='d' AND relname='t'",
    )
    .rows;
    assert!(
        matches!(recreated.as_slice(), [row] if matches!(&row[0], Cell::UInt(id) if *id > table_id))
    );

    sql(&mut sys, "BEGIN");
    sql(&mut sys, "CREATE INDEX rollback_idx ON d.t(id)");
    assert_eq!(
        sql(&mut sys, "SELECT count(*) FROM information_schema.statistics WHERE table_schema='d' AND table_name='t' AND index_name='rollback_idx'").rows,
        vec![vec![Cell::Int(1)]]
    );
    sql(&mut sys, "ROLLBACK");
    assert_eq!(
        sql(&mut sys, "SELECT count(*) FROM information_schema.statistics WHERE table_schema='d' AND table_name='t' AND index_name='rollback_idx'").rows,
        vec![vec![Cell::Int(0)]]
    );
}

#[test]
fn statistics_is_public_but_catalog_joins_keep_source_grants() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut sys = engine.session();
    for statement in [
        "CREATE ROLE r",
        "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
        "CREATE DATABASE d",
        "CREATE TABLE d.t(id INT PRIMARY KEY)",
        "GRANT SELECT ON TABLE mo_catalog.mo_indexes TO r",
    ] {
        sql(&mut sys, statement);
    }
    let identity = engine
        .internal_account_user("sys", "u", Some("r"))
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(identity).unwrap();
    assert_eq!(
        sql(&mut user, "SELECT column_name FROM information_schema.statistics WHERE table_schema='d' AND table_name='t'").rows,
        vec![vec![Cell::Text("id".into())]]
    );
    assert_eq!(
        sql(&mut user, "SELECT column_name FROM information_schema.columns WHERE table_schema='d' AND table_name='t'").rows,
        vec![vec![Cell::Text("id".into())]]
    );
    let join = "SELECT idx.column_name FROM mo_catalog.mo_indexes idx JOIN mo_catalog.mo_tables tbl ON idx.table_id=tbl.rel_id WHERE tbl.reldatabase='d' AND tbl.relname='t'";
    assert!(user.execute(join, &[], false).is_err());
    sql(&mut sys, "GRANT SELECT ON TABLE mo_catalog.mo_tables TO r");
    assert_eq!(
        sql(&mut user, join).rows,
        vec![vec![Cell::Text("id".into())]]
    );
    let triple = "SELECT col.attname FROM mo_catalog.mo_indexes idx JOIN mo_catalog.mo_tables tbl ON idx.table_id=tbl.rel_id JOIN mo_catalog.mo_columns col ON idx.table_id=col.att_relname_id AND idx.column_name=col.attname WHERE tbl.reldatabase='d' AND tbl.relname='t'";
    assert!(user.execute(triple, &[], false).is_err());
    sql(&mut sys, "GRANT SELECT ON TABLE mo_catalog.mo_columns TO r");
    assert_eq!(
        sql(&mut user, triple).rows,
        vec![vec![Cell::Text("id".into())]]
    );

    drop((sys, user));
    fixture.engine.take();
    #[cfg(feature = "rocks-sql")]
    {
        let db = physical::open(&fixture.path);
        let key = physical::key("catalog_v1", b"d.t");
        let mut schema: serde_json::Value =
            serde_json::from_slice(&db.get(key).unwrap().unwrap()).unwrap();
        let object = schema.as_object_mut().unwrap();
        for key in ["id", "database_id", "primary_id"] {
            object.remove(key);
        }
        object.insert("primary".into(), serde_json::Value::Null);
        object.insert("indexes".into(), serde_json::json!([]));
        db.put(physical::key("databases_v1", b"information_schema"), [1u8])
            .unwrap();
        db.put(
            physical::key("catalog_v1", b"information_schema.statistics"),
            serde_json::to_vec(&schema).unwrap(),
        )
        .unwrap();
    }
    #[cfg(not(feature = "rocks-sql"))]
    {
        let db = redb::Database::open(fixture.path.join("mors.redb")).unwrap();
        let tx = db.begin_write().unwrap();
        let catalog_definition = redb::TableDefinition::<&str, &[u8]>::new("catalog_v1");
        let schema = {
            let catalog = tx.open_table(catalog_definition).unwrap();
            let value = catalog.get("d.t").unwrap().unwrap();
            let mut schema: serde_json::Value = serde_json::from_slice(value.value()).unwrap();
            let object = schema.as_object_mut().unwrap();
            for key in ["id", "database_id", "primary_id"] {
                object.remove(key);
            }
            object.insert("primary".into(), serde_json::Value::Null);
            object.insert("indexes".into(), serde_json::json!([]));
            serde_json::to_vec(&schema).unwrap()
        };
        tx.open_table(redb::TableDefinition::<&str, u8>::new("databases_v1"))
            .unwrap()
            .insert("information_schema", 1)
            .unwrap();
        tx.open_table(catalog_definition)
            .unwrap()
            .insert("information_schema.statistics", schema.as_slice())
            .unwrap();
        tx.commit().unwrap();
        drop(db);
    }

    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    let identity = engine
        .internal_account_user("sys", "u", Some("r"))
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(identity).unwrap();
    assert!(
        user.execute("SELECT id FROM information_schema.statistics", &[], false,)
            .is_err()
    );
}

#[test]
fn open_backfills_legacy_identity_metadata_without_raising_format_version() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE DATABASE d");
    sql(
        &mut session,
        "CREATE TABLE d.t(id INT PRIMARY KEY, value INT, INDEX idx(value))",
    );
    drop(session);
    fixture.engine.take();

    #[cfg(feature = "rocks-sql")]
    let version = {
        let db = physical::open(&fixture.path);
        for name in physical::keys_in(&db, "catalog_v1") {
            let key = physical::key("catalog_v1", name.as_bytes());
            let mut schema: serde_json::Value =
                serde_json::from_slice(&db.get(&key).unwrap().unwrap()).unwrap();
            let object = schema.as_object_mut().unwrap();
            for key in ["id", "database_id", "primary_id"] {
                object.remove(key);
            }
            for index in object["indexes"].as_array_mut().unwrap() {
                index.as_object_mut().unwrap().remove("id");
            }
            db.put(key, serde_json::to_vec(&schema).unwrap()).unwrap();
        }
        for name in physical::keys_in(&db, "database_ids_v1") {
            db.delete(physical::key("database_ids_v1", name.as_bytes()))
                .unwrap();
        }
        let version = u64::from_le_bytes(
            db.get(physical::key("format", b"version"))
                .unwrap()
                .unwrap()
                .try_into()
                .unwrap(),
        );
        for name in [b"last_relation_id".as_slice(), b"last_index_id"] {
            db.delete(physical::key("format", name)).unwrap();
        }
        version
    };
    #[cfg(not(feature = "rocks-sql"))]
    let version = {
        let db = redb::Database::open(fixture.path.join("mors.redb")).unwrap();
        let tx = db.begin_write().unwrap();
        let catalog_definition = redb::TableDefinition::<&str, &[u8]>::new("catalog_v1");
        let mut schemas = Vec::new();
        for entry in tx.open_table(catalog_definition).unwrap().iter().unwrap() {
            let (key, value) = entry.unwrap();
            let mut schema: serde_json::Value = serde_json::from_slice(value.value()).unwrap();
            let object = schema.as_object_mut().unwrap();
            object.remove("id");
            object.remove("database_id");
            object.remove("primary_id");
            for index in object["indexes"].as_array_mut().unwrap() {
                index.as_object_mut().unwrap().remove("id");
            }
            schemas.push((key.value().to_owned(), serde_json::to_vec(&schema).unwrap()));
        }
        for (key, schema) in schemas {
            tx.open_table(catalog_definition)
                .unwrap()
                .insert(key.as_str(), schema.as_slice())
                .unwrap();
        }
        let ids_definition = redb::TableDefinition::<&str, u64>::new("database_ids_v1");
        let database_keys = tx
            .open_table(ids_definition)
            .unwrap()
            .iter()
            .unwrap()
            .map(|entry| entry.unwrap().0.value().to_owned())
            .collect::<Vec<_>>();
        for key in database_keys {
            tx.open_table(ids_definition)
                .unwrap()
                .remove(key.as_str())
                .unwrap();
        }
        let format_definition = redb::TableDefinition::<&str, u64>::new("format");
        let version = tx
            .open_table(format_definition)
            .unwrap()
            .get("version")
            .unwrap()
            .unwrap()
            .value();
        tx.open_table(format_definition)
            .unwrap()
            .remove("last_relation_id")
            .unwrap();
        tx.open_table(format_definition)
            .unwrap()
            .remove("last_index_id")
            .unwrap();
        tx.commit().unwrap();
        drop(db);
        version
    };
    assert_eq!(version, 67);

    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    let query = "SELECT idx.table_id,tbl.rel_id,idx.database_id,tbl.reldatabase_id FROM mo_catalog.mo_indexes idx JOIN mo_catalog.mo_tables tbl ON idx.table_id=tbl.rel_id WHERE tbl.reldatabase='d' AND tbl.relname='t' AND idx.name='PRIMARY'";
    let restored = sql(&mut session, query).rows;
    assert_eq!(restored.len(), 1);
    assert_eq!(restored[0][0], restored[0][1]);
    assert_eq!(restored[0][2], restored[0][3]);
    drop(session);
    fixture.engine.take();
    #[cfg(feature = "rocks-sql")]
    assert_eq!(physical::format_version(&fixture.path), version);
    #[cfg(not(feature = "rocks-sql"))]
    {
        let db = redb::Database::open(fixture.path.join("mors.redb")).unwrap();
        let tx = db.begin_read().unwrap();
        assert_eq!(
            tx.open_table(redb::TableDefinition::<&str, u64>::new("format"))
                .unwrap()
                .get("version")
                .unwrap()
                .unwrap()
                .value(),
            version
        );
        drop(tx);
        drop(db);
    }
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    assert_eq!(sql(&mut session, query).rows, restored);
}

#[test]
fn information_schema_relations_project_metadata_in_the_current_account() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut sys = engine.session();
    sql(
        &mut sys,
        "CREATE ACCOUNT acct ADMIN_NAME admin IDENTIFIED BY 'synthetic'",
    );
    let tenant = engine
        .internal_account_admin("acct", "admin")
        .unwrap()
        .unwrap()
        .tenant;
    let mut admin = engine.session_for_tenant(tenant).unwrap();
    for statement in [
        "CREATE DATABASE sys_d",
        "CREATE TABLE sys_d.t(id INT AUTO_INCREMENT PRIMARY KEY, note VARCHAR(8))",
        "INSERT INTO sys_d.t(note) VALUES('a')",
        "create view sys_d.v  as select * from sys_d.t",
    ] {
        sql(&mut sys, statement);
    }
    for statement in [
        "CREATE DATABASE acct_d",
        "CREATE TABLE acct_d.t(id INT)",
        "create view acct_d.v  as select * from acct_d.t",
    ] {
        sql(&mut admin, statement);
    }

    let text = |value: &str| Cell::Text(value.into());
    let schemata = sql(
        &mut sys,
        "SELECT * FROM information_schema.schemata WHERE schema_name='sys_d'",
    );
    assert_eq!(schemata.columns.len(), 6);
    assert_eq!(
        schemata.rows,
        vec![vec![
            text("def"),
            text("sys_d"),
            text("utf8mb4"),
            text("utf8mb4_0900_ai_ci"),
            Cell::Null,
            text("NO"),
        ]]
    );
    assert!(
        sql(
            &mut sys,
            "SELECT schema_name FROM information_schema.schemata WHERE schema_name='acct_d'"
        )
        .rows
        .is_empty()
    );
    for database in ["acct_d", "information_schema", "mo_catalog"] {
        assert_eq!(
            sql(
                &mut admin,
                &format!(
                    "SELECT schema_name FROM information_schema.schemata WHERE schema_name='{database}'"
                )
            )
            .rows,
            vec![vec![text(database)]]
        );
    }
    assert!(
        sql(
            &mut admin,
            "SELECT schema_name FROM information_schema.schemata WHERE schema_name='sys_d'"
        )
        .rows
        .is_empty()
    );

    let tables = sql(
        &mut sys,
        "SELECT * FROM information_schema.tables WHERE table_schema='sys_d' AND table_name='t'",
    );
    assert_eq!(tables.columns.len(), 21);
    assert_eq!(tables.rows.len(), 1);
    let row = &tables.rows[0];
    assert_eq!(
        &row[..8],
        &[
            text("def"),
            text("sys_d"),
            text("t"),
            text("BASE TABLE"),
            text("Tae"),
            Cell::Int(10),
            text("Compressed"),
            Cell::Int(0),
        ]
    );
    assert_eq!(row[13], Cell::UInt(2));
    assert!(
        matches!(&row[14], Cell::Timestamp(value) if value.len() == 26 && value.ends_with(".000000"))
    );
    assert_eq!(row[15], row[14]);
    assert_eq!(row[16], row[14]);
    assert_eq!(row[17], text("utf8mb4_0900_ai_ci"));
    assert_eq!(row[19], text(""));
    assert_eq!(row[20], text(""));
    assert_eq!(
        sql(
            &mut sys,
            "SELECT auto_increment FROM information_schema.tables WHERE table_schema='sys_d' AND table_name='v'"
        )
        .rows,
        vec![vec![Cell::Null]]
    );
    assert_eq!(
        sql(
            &mut sys,
            "SELECT table_schema FROM information_schema.tables WHERE table_name='t'"
        )
        .rows,
        vec![vec![text("sys_d")]]
    );
    assert_eq!(
        sql(
            &mut admin,
            "SELECT table_schema FROM information_schema.tables WHERE table_name='t'"
        )
        .rows,
        vec![vec![text("acct_d")]]
    );
    let information_tables = [
        ("character_sets", "BASE TABLE"),
        ("collations", "BASE TABLE"),
        ("column_privileges", "BASE TABLE"),
        ("columns", "SYSTEM VIEW"),
        ("engines", "BASE TABLE"),
        ("events", "BASE TABLE"),
        ("files", "BASE TABLE"),
        ("key_column_usage", "BASE TABLE"),
        ("keywords", "BASE TABLE"),
        ("parameters", "BASE TABLE"),
        ("partitions", "SYSTEM VIEW"),
        ("processlist", "SYSTEM VIEW"),
        ("profiling", "BASE TABLE"),
        ("referential_constraints", "SYSTEM VIEW"),
        ("routines", "BASE TABLE"),
        ("schema_privileges", "BASE TABLE"),
        ("schemata", "SYSTEM VIEW"),
        ("statistics", "SYSTEM VIEW"),
        ("table_constraints", "SYSTEM VIEW"),
        ("table_privileges", "BASE TABLE"),
        ("tables", "SYSTEM VIEW"),
        ("triggers", "BASE TABLE"),
        ("user_privileges", "BASE TABLE"),
        ("views", "SYSTEM VIEW"),
    ];
    assert_eq!(
        sql(
            &mut sys,
            "SELECT table_name,table_type FROM information_schema.tables WHERE table_schema='information_schema' ORDER BY table_name"
        )
        .rows,
        information_tables
            .into_iter()
            .map(|(name, kind)| vec![text(name), text(kind)])
            .collect::<Vec<_>>()
    );
    assert_eq!(
        sql(
            &mut sys,
            "SELECT table_type,engine FROM information_schema.tables WHERE table_schema='mo_catalog' AND table_name='mo_tables'"
        )
        .rows,
        vec![vec![text("BASE TABLE"), text("Tae")]]
    );
    assert_eq!(
        sql(&mut sys, "SHOW TABLES FROM information_schema").rows,
        information_tables
            .into_iter()
            .map(|(name, _)| vec![text(name)])
            .collect::<Vec<_>>()
    );

    let views = sql(
        &mut sys,
        "SELECT * FROM information_schema.views WHERE table_schema='sys_d' AND table_name='v'",
    );
    assert_eq!(views.columns.len(), 10);
    assert_eq!(
        views.rows,
        vec![vec![
            text("def"),
            text("sys_d"),
            text("v"),
            text("create view sys_d.v  as select * from sys_d.t;"),
            text("NONE"),
            text("YES"),
            text("dump@localhost"),
            text("DEFINER"),
            text("utf8mb4"),
            text("utf8mb4_0900_ai_ci"),
        ]]
    );
    assert_eq!(
        sql(
            &mut admin,
            "SELECT view_definition,definer FROM information_schema.views WHERE table_schema='acct_d' AND table_name='v'"
        )
        .rows,
        vec![vec![
            text("create view acct_d.v  as select * from acct_d.t;"),
            text("admin@localhost"),
        ]]
    );
    assert!(
        sql(
            &mut admin,
            "SELECT table_name FROM information_schema.views WHERE table_schema='sys_d'"
        )
        .rows
        .is_empty()
    );

    sql(&mut sys, "BEGIN");
    sql(&mut sys, "CREATE TABLE sys_d.tx(id INT AUTO_INCREMENT)");
    sql(&mut sys, "CREATE VIEW sys_d.txv AS SELECT id FROM sys_d.tx");
    assert_eq!(
        sql(
            &mut sys,
            "SELECT count(*) FROM information_schema.tables WHERE table_schema='sys_d' AND table_name='tx'"
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(
            &mut sys,
            "SELECT auto_increment FROM information_schema.tables WHERE table_schema='sys_d' AND table_name='tx'"
        )
        .rows,
        vec![vec![Cell::UInt(1)]]
    );
    sql(&mut sys, "ROLLBACK");
    for relation in ["tables", "views"] {
        assert!(
            sql(
                &mut sys,
                &format!(
                    "SELECT table_name FROM information_schema.{relation} WHERE table_schema='sys_d' AND table_name LIKE 'tx%'"
                )
            )
            .rows
            .is_empty()
        );
    }

    drop((sys, admin));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut sys = fixture.session();
    assert_eq!(
        sql(
            &mut sys,
            "SELECT auto_increment,create_time FROM information_schema.tables WHERE table_schema='sys_d' AND table_name='t'"
        )
        .rows,
        vec![vec![Cell::UInt(2), row[14].clone()]]
    );
    assert_eq!(
        sql(
            &mut sys,
            "SELECT view_definition,definer FROM information_schema.views WHERE table_schema='sys_d' AND table_name='v'"
        )
        .rows,
        vec![vec![
            text("create view sys_d.v  as select * from sys_d.t;"),
            text("dump@localhost"),
        ]]
    );
}

#[test]
fn information_schema_is_public_and_view_definer_uses_the_creator_id() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut sys = engine.session();
    for statement in [
        "CREATE ROLE maker",
        "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE maker",
        "CREATE DATABASE d",
        "CREATE TABLE d.t(id INT)",
        "GRANT CREATE VIEW ON DATABASE d TO maker",
        "GRANT SELECT ON TABLE d.t TO maker",
    ] {
        sql(&mut sys, statement);
    }
    let identity = engine
        .internal_account_user("sys", "u", Some("maker"))
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(identity).unwrap();
    sql(&mut user, "CREATE VIEW d.user_v AS SELECT id FROM d.t");
    for relation in ["schemata", "tables", "views"] {
        let target = if relation == "schemata" {
            "schema_name"
        } else {
            "table_schema"
        };
        assert_eq!(
            sql(
                &mut user,
                &format!("SELECT {target} FROM information_schema.{relation} WHERE {target}='d'")
            )
            .rows,
            if relation == "tables" {
                vec![vec![Cell::Text("d".into())], vec![Cell::Text("d".into())]]
            } else {
                vec![vec![Cell::Text("d".into())]]
            }
        );
    }
    drop((sys, user));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut sys = fixture.session();
    assert_eq!(
        sql(
            &mut sys,
            "SELECT definer FROM information_schema.views WHERE table_schema='d' AND table_name='user_v'"
        )
        .rows,
        vec![vec![Cell::Text("u@localhost".into())]]
    );
    sql(&mut sys, "DROP USER u");
    assert_eq!(
        sql(
            &mut sys,
            "SELECT definer FROM information_schema.views WHERE table_schema='d' AND table_name='user_v'"
        )
        .rows,
        vec![vec![Cell::Null]]
    );
}

#[test]
fn relation_creation_metadata_requires_v67_and_a_valid_timestamp() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE default.t(id INT)");
    sql(
        &mut session,
        "CREATE VIEW default.v AS SELECT id FROM default.t",
    );
    drop(session);
    fixture.engine.take();

    #[cfg(feature = "rocks-sql")]
    physical::open(&fixture.path)
        .put(physical::key("format", b"version"), 66u64.to_le_bytes())
        .unwrap();
    #[cfg(not(feature = "rocks-sql"))]
    {
        let db = redb::Database::open(fixture.path.join("mors.redb")).unwrap();
        let tx = db.begin_write().unwrap();
        let format = redb::TableDefinition::<&str, u64>::new("format");
        tx.open_table(format)
            .unwrap()
            .insert("version", 66)
            .unwrap();
        tx.commit().unwrap();
        drop(db);
    }
    assert!(Engine::open(&fixture.path).is_err());

    #[cfg(feature = "rocks-sql")]
    physical::open(&fixture.path)
        .put(physical::key("format", b"version"), 67u64.to_le_bytes())
        .unwrap();
    #[cfg(not(feature = "rocks-sql"))]
    {
        let db = redb::Database::open(fixture.path.join("mors.redb")).unwrap();
        let tx = db.begin_write().unwrap();
        tx.open_table(redb::TableDefinition::<&str, u64>::new("format"))
            .unwrap()
            .insert("version", 67)
            .unwrap();
        tx.commit().unwrap();
        drop(db);
    }
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    assert_eq!(
        sql(
            &mut session,
            "SELECT view_definition FROM information_schema.views WHERE table_schema='default' AND table_name='v'"
        )
        .rows,
        vec![vec![Cell::Text(
            "CREATE VIEW default.v AS SELECT id FROM default.t;".into()
        )]]
    );
    drop(session);
    fixture.engine.take();
    #[cfg(feature = "rocks-sql")]
    {
        let db = physical::open(&fixture.path);
        let key = physical::key("catalog_v1", b"default.t");
        let mut schema: serde_json::Value =
            serde_json::from_slice(&db.get(&key).unwrap().unwrap()).unwrap();
        schema["created_time"] = "invalid".into();
        db.put(key, serde_json::to_vec(&schema).unwrap()).unwrap();
    }
    #[cfg(not(feature = "rocks-sql"))]
    {
        let db = redb::Database::open(fixture.path.join("mors.redb")).unwrap();
        let tx = db.begin_write().unwrap();
        let catalog = redb::TableDefinition::<&str, &[u8]>::new("catalog_v1");
        let mut table = tx.open_table(catalog).unwrap();
        let mut schema: serde_json::Value =
            serde_json::from_slice(table.get("default.t").unwrap().unwrap().value()).unwrap();
        schema["created_time"] = "invalid".into();
        table
            .insert("default.t", serde_json::to_vec(&schema).unwrap().as_slice())
            .unwrap();
        drop(table);
        tx.commit().unwrap();
        drop(db);
    }
    let error = match Engine::open(&fixture.path) {
        Ok(_) => panic!("accepted invalid relation creation time"),
        Err(error) => error,
    };
    assert!(
        error.message.contains("invalid stored TIMESTAMP"),
        "{error:?}"
    );
}

#[test]
#[ignore = "requires MORS_V66_BINARY pointing at the frozen v66 reader"]
fn v66_reader_refuses_relation_creation_metadata() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE default.t(id INT)");
    sql(
        &mut session,
        "CREATE VIEW default.v AS SELECT id FROM default.t",
    );
    drop(session);
    fixture.engine.take();
    let database = redb::Database::open(fixture.path.join("mors.redb")).unwrap();
    let tx = database.begin_read().unwrap();
    let format = redb::TableDefinition::<&str, u64>::new("format");
    assert_eq!(
        tx.open_table(format)
            .unwrap()
            .get("version")
            .unwrap()
            .unwrap()
            .value(),
        67
    );
    drop(tx);
    drop(database);

    let out = std::process::Command::new(std::env::var("MORS_V66_BINARY").unwrap())
        .args([
            "serve",
            "--data",
            fixture.path.to_str().unwrap(),
            "--listen",
            "127.0.0.1:0",
            "--user",
            "fixture",
        ])
        .env("MORS_PASSWORD", "synthetic-test-only")
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("unsupported storage format"));
}

#[test]
fn identity_catalog_ids_are_mo_compatible_stable_and_tenant_scoped() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    engine.initialize_bootstrap("root", [7; 20]).unwrap();
    let mut sys = engine.session();
    sql(&mut sys, "CREATE ROLE r");
    sql(
        &mut sys,
        "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
    );
    sql(&mut sys, "CREATE USER p IDENTIFIED BY 'synthetic'");
    sql(
        &mut sys,
        "CREATE ACCOUNT acct ADMIN_NAME admin IDENTIFIED BY 'synthetic'",
    );
    sql(&mut sys, "CREATE DATABASE d");
    let tenant = engine
        .internal_account_admin("acct", "admin")
        .unwrap()
        .unwrap()
        .tenant;
    let mut account = engine.session_for_tenant(tenant).unwrap();
    sql(&mut account, "CREATE ROLE r");
    sql(
        &mut account,
        "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
    );
    sql(&mut account, "CREATE USER p IDENTIFIED BY 'synthetic'");
    sql(&mut account, "CREATE DATABASE d");

    let current = sql(&mut account, "SELECT current_account_id()");
    assert_eq!(current.columns[0].kind.as_str(), "uint32");
    assert_eq!(current.rows, vec![vec![Cell::Int(tenant as i64)]]);
    assert_eq!(
        sql(&mut sys, "SELECT current_account_id()").rows,
        vec![vec![Cell::Int(0)]]
    );
    let roles = "SELECT role_id,role_name FROM mo_catalog.mo_role ORDER BY role_id";
    let users = "SELECT user_id,user_name FROM mo_catalog.mo_user ORDER BY user_id";
    let sys_roles = sql(&mut sys, roles).rows;
    let account_roles = sql(&mut account, roles).rows;
    assert_eq!(
        sys_roles,
        vec![
            vec![Cell::Int(0), Cell::Text("moadmin".into())],
            vec![Cell::Int(1), Cell::Text("public".into())],
            vec![Cell::Int(3), Cell::Text("r".into())],
        ]
    );
    assert_eq!(
        account_roles,
        vec![
            vec![Cell::Int(1), Cell::Text("public".into())],
            vec![Cell::Int(2), Cell::Text("accountadmin".into())],
            vec![Cell::Int(6), Cell::Text("r".into())],
        ]
    );
    let sys_users = sql(&mut sys, users).rows;
    let account_users = sql(&mut account, users).rows;
    assert_eq!(
        sys_users,
        vec![
            vec![Cell::Int(0), Cell::Text("root".into())],
            vec![Cell::Int(4), Cell::Text("u".into())],
            vec![Cell::Int(5), Cell::Text("p".into())],
        ]
    );
    assert_eq!(
        account_users,
        vec![
            vec![Cell::Int(2), Cell::Text("admin".into())],
            vec![Cell::Int(7), Cell::Text("u".into())],
            vec![Cell::Int(8), Cell::Text("p".into())],
        ]
    );
    let default_roles = "SELECT users.user_name,roles.role_name FROM mo_catalog.mo_user AS users JOIN mo_catalog.mo_role AS roles ON roles.role_id=users.default_role ORDER BY users.user_name";
    assert_eq!(
        sql(&mut sys, default_roles).rows,
        vec![
            vec![Cell::Text("p".into()), Cell::Text("public".into())],
            vec![Cell::Text("root".into()), Cell::Text("moadmin".into())],
            vec![Cell::Text("u".into()), Cell::Text("r".into())],
        ]
    );
    assert_eq!(
        sql(&mut account, default_roles).rows,
        vec![
            vec![
                Cell::Text("admin".into()),
                Cell::Text("accountadmin".into())
            ],
            vec![Cell::Text("p".into()), Cell::Text("public".into())],
            vec![Cell::Text("u".into()), Cell::Text("r".into())],
        ]
    );
    let default_role_readback = "SELECT count(*) FROM mo_catalog.mo_user AS users JOIN mo_catalog.mo_role AS roles ON roles.role_id=users.default_role WHERE users.user_name='u' AND roles.role_name='r'";
    assert_eq!(
        sql(&mut sys, default_role_readback).rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(&mut account, default_role_readback).rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(
            &mut sys,
            "SELECT account_id,account_name FROM mo_catalog.mo_account ORDER BY account_id"
        )
        .rows,
        vec![
            vec![Cell::Int(0), Cell::Text("sys".into())],
            vec![Cell::Int(1), Cell::Text("acct".into())],
        ]
    );
    let discovery = sql(
        &mut sys,
        "SELECT d.account_id,a.account_name,d.datname,d.dat_id FROM mo_catalog.mo_database AS d JOIN mo_catalog.mo_account AS a ON a.account_id=d.account_id WHERE d.datname='d' ORDER BY d.account_id",
    );
    assert_eq!(discovery.rows.len(), 2);
    assert_eq!(
        discovery.rows[0][..3],
        [
            Cell::Int(0),
            Cell::Text("sys".into()),
            Cell::Text("d".into())
        ]
    );
    assert_eq!(
        discovery.rows[1][..3],
        [
            Cell::Int(1),
            Cell::Text("acct".into()),
            Cell::Text("d".into())
        ]
    );

    drop((sys, account));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    let mut sys = engine.session();
    let mut account = engine.session_for_tenant(tenant).unwrap();
    assert_eq!(sql(&mut sys, roles).rows, sys_roles);
    assert_eq!(sql(&mut account, roles).rows, account_roles);
    assert_eq!(sql(&mut sys, users).rows, sys_users);
    assert_eq!(sql(&mut account, users).rows, account_users);
    assert_eq!(
        sql(&mut sys, default_role_readback).rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(&mut account, default_role_readback).rows,
        vec![vec![Cell::Int(1)]]
    );
    sql(&mut account, "ALTER ROLE r RENAME TO renamed");
    assert_eq!(
        sql(
            &mut account,
            "SELECT roles.role_name FROM mo_catalog.mo_user AS users JOIN mo_catalog.mo_role AS roles ON roles.role_id=users.default_role WHERE users.user_name='u'"
        )
        .rows,
        vec![vec![Cell::Text("renamed".into())]]
    );
    assert_eq!(
        sql(&mut sys, default_role_readback).rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(&mut account, default_role_readback).rows,
        vec![vec![Cell::Int(0)]]
    );
}

#[test]
fn hidden_columns_and_create_sql_support_moi_catalog_reads() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    engine.create_tenant_namespace(1).unwrap();
    let mut sys = engine.session();
    let mut tenant = engine.session_for_tenant(1).unwrap();
    for session in [&mut sys, &mut tenant] {
        sql(session, "CREATE DATABASE d");
        sql(session, "CREATE TABLE d.empty(id INT)");
        sql(session, "CREATE TABLE d.cp(a INT, b INT, PRIMARY KEY(a,b))");
    }
    sql(
        &mut sys,
        "CREATE TABLE d.t(id INT PRIMARY KEY, note VARCHAR(12) DEFAULT 'x')",
    );
    sql(&mut tenant, "CREATE TABLE d.t(tenant_id BIGINT)");

    assert_eq!(
        sql(
            &mut sys,
            "SELECT attname,attnum,att_is_hidden FROM mo_catalog.mo_columns WHERE account_id=current_account_id() AND att_database='d' AND att_relname='empty' ORDER BY attnum"
        )
        .rows,
        vec![
            vec![Cell::Text("id".into()), Cell::Int(1), Cell::Int(0)],
            vec![Cell::Text("__mo_fake_pk_col".into()), Cell::Int(2), Cell::Int(1)],
            vec![Cell::Text("__mo_rowid".into()), Cell::Int(3), Cell::Int(1)],
        ]
    );
    assert_eq!(
        sql(
            &mut sys,
            "SELECT attname,att_is_hidden FROM mo_catalog.mo_columns WHERE account_id=current_account_id() AND att_database='d' AND att_relname='cp' ORDER BY attnum"
        )
        .rows,
        vec![
            vec![Cell::Text("a".into()), Cell::Int(0)],
            vec![Cell::Text("b".into()), Cell::Int(0)],
            vec![Cell::Text("__mo_cpkey_col".into()), Cell::Int(1)],
            vec![Cell::Text("__mo_rowid".into()), Cell::Int(1)],
        ]
    );
    assert_eq!(
        sql(
            &mut sys,
            "SELECT attname,att_is_hidden FROM mo_catalog.mo_columns WHERE account_id=current_account_id() AND att_database='d' AND att_relname='t' ORDER BY attnum"
        )
        .rows,
        vec![
            vec![Cell::Text("id".into()), Cell::Int(0)],
            vec![Cell::Text("note".into()), Cell::Int(0)],
            vec![Cell::Text("__mo_rowid".into()), Cell::Int(1)],
        ]
    );
    assert_eq!(
        sql(
            &mut sys,
            "SELECT column_name FROM information_schema.columns WHERE table_schema='d' AND table_name='t' ORDER BY ordinal_position"
        )
        .rows,
        vec![vec![Cell::Text("id".into())], vec![Cell::Text("note".into())]]
    );
    let visible = sql(
        &mut sys,
        "SELECT c.TABLE_NAME,c.COLUMN_NAME FROM information_schema.COLUMNS AS c LEFT JOIN mo_catalog.mo_columns AS mc ON mc.account_id=current_account_id() AND mc.att_database=c.TABLE_SCHEMA AND LOWER(mc.att_relname)=LOWER(c.TABLE_NAME) AND mc.attname=c.COLUMN_NAME WHERE c.TABLE_SCHEMA='d' AND COALESCE(mc.att_is_hidden,0)=0 ORDER BY c.TABLE_NAME,c.ORDINAL_POSITION",
    );
    assert_eq!(
        visible.rows,
        vec![
            vec![Cell::Text("cp".into()), Cell::Text("a".into())],
            vec![Cell::Text("cp".into()), Cell::Text("b".into())],
            vec![Cell::Text("empty".into()), Cell::Text("id".into())],
            vec![Cell::Text("t".into()), Cell::Text("id".into())],
            vec![Cell::Text("t".into()), Cell::Text("note".into())],
        ]
    );

    let read_create = "SELECT rel_createsql FROM mo_catalog.mo_tables WHERE account_id=current_account_id() AND reldatabase='d' AND LOWER(relname)=LOWER('T')";
    let created = sql(&mut sys, read_create);
    assert_eq!(created.rows.len(), 1);
    let Cell::Text(ddl) = &created.rows[0][0] else {
        panic!("missing persistent CREATE SQL")
    };
    assert!(ddl.contains("CREATE TABLE `t`"));
    assert!(ddl.contains("DEFAULT 'x'"));
    assert_eq!(
        sql(&mut sys, "SHOW CREATE TABLE d.t").rows[0][1],
        created.rows[0][0]
    );
    let tenant_ddl = sql(&mut tenant, read_create);
    assert_ne!(tenant_ddl.rows, created.rows);
    sql(&mut sys, "ALTER TABLE d.t ADD COLUMN amount INT DEFAULT 3");
    let altered = sql(&mut sys, read_create);
    assert_ne!(altered.rows, created.rows);
    assert_eq!(
        sql(&mut sys, "SHOW CREATE TABLE d.t").rows[0][1],
        altered.rows[0][0]
    );
}

#[test]
fn relation_statistics_use_the_current_tenant_transaction_and_empty_tables() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    engine.create_tenant_namespace(1).unwrap();
    let mut sys = engine.session();
    let mut tenant = engine.session_for_tenant(1).unwrap();
    for session in [&mut sys, &mut tenant] {
        sql(session, "CREATE DATABASE d");
        sql(session, "CREATE TABLE d.t(id INT)");
        sql(session, "CREATE TABLE d.empty(id INT)");
    }
    sql(&mut sys, "INSERT INTO d.t VALUES (1),(2)");
    sql(&mut tenant, "INSERT INTO d.t VALUES (9)");

    let stats = "SELECT mo_table_rows('d','t'),mo_table_size('d','t'),mo_table_rows('d','empty'),mo_table_size('d','empty')";
    let sys_stats = sql(&mut sys, stats).rows;
    let tenant_stats = sql(&mut tenant, stats).rows;
    assert_eq!(sys_stats[0][0], Cell::Int(2));
    assert!(matches!(sys_stats[0][1], Cell::Int(bytes) if bytes > 0));
    assert_eq!(sys_stats[0][2..], [Cell::Int(0), Cell::Int(0)]);
    assert_eq!(tenant_stats[0][0], Cell::Int(1));
    assert!(matches!(tenant_stats[0][1], Cell::Int(bytes) if bytes > 0));
    assert_eq!(tenant_stats[0][2..], [Cell::Int(0), Cell::Int(0)]);
    assert_eq!(
        sql(
            &mut sys,
            "SELECT mo_table_rows(NULL,'t'),mo_table_size('d',NULL)"
        )
        .rows,
        vec![vec![Cell::Null, Cell::Null]]
    );
    assert!(
        sys.execute("SELECT mo_table_rows('d','missing')", &[], false)
            .is_err()
    );

    sql(&mut sys, "BEGIN");
    sql(&mut sys, "INSERT INTO d.t VALUES (3)");
    assert_eq!(
        sql(&mut sys, "SELECT mo_table_rows('d','t')").rows,
        vec![vec![Cell::Int(3)]]
    );
    assert_eq!(
        sql(&mut tenant, "SELECT mo_table_rows('d','t')").rows,
        vec![vec![Cell::Int(1)]]
    );
    sql(&mut sys, "ROLLBACK");
    assert_eq!(
        sql(&mut sys, "SELECT mo_table_rows('d','t') FROM d.t").rows,
        vec![vec![Cell::Int(2)], vec![Cell::Int(2)]]
    );

    let statuses = sql(
        &mut sys,
        "SELECT t.TABLE_SCHEMA,t.TABLE_NAME,mo_table_rows(t.TABLE_SCHEMA,t.TABLE_NAME),mo_table_size(t.TABLE_SCHEMA,t.TABLE_NAME),t.TABLE_COMMENT,mt.rel_createsql FROM information_schema.TABLES AS t LEFT JOIN mo_catalog.mo_tables AS mt ON mt.account_id=current_account_id() AND mt.reldatabase=t.TABLE_SCHEMA AND LOWER(mt.relname)=LOWER(t.TABLE_NAME) WHERE t.TABLE_SCHEMA='d' AND t.TABLE_TYPE='BASE TABLE' ORDER BY t.TABLE_SCHEMA,t.TABLE_NAME",
    );
    assert_eq!(statuses.rows.len(), 2);
    assert_eq!(
        statuses.rows[0][1..4],
        [Cell::Text("empty".into()), Cell::Int(0), Cell::Int(0)]
    );
    assert_eq!(
        statuses.rows[1][1..3],
        [Cell::Text("t".into()), Cell::Int(2)]
    );
    assert!(matches!(statuses.rows[1][3], Cell::Int(bytes) if bytes > 0));
    assert!(
        statuses
            .rows
            .iter()
            .all(|row| matches!(&row[5], Cell::Text(ddl) if ddl.starts_with("CREATE TABLE")))
    );
}
