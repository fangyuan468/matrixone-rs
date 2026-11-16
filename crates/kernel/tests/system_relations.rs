mod common;

use common::{Fixture, sql};
use mors_kernel::engine::Cell;

fn text(value: &str) -> Cell {
    Cell::Text(value.into())
}

#[test]
fn static_mysql_and_information_schema_metadata_follow_mo() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    assert_eq!(
        sql(&mut session, "SHOW TABLES FROM mysql").rows,
        [
            "columns_priv",
            "db",
            "procs_priv",
            "role_edges",
            "tables_priv",
            "user"
        ]
        .into_iter()
        .map(|name| vec![text(name)])
        .collect::<Vec<_>>()
    );
    let user = sql(&mut session, "SELECT * FROM mysql.user");
    assert!(user.rows.is_empty());
    assert_eq!(user.columns.len(), 51);
    assert_eq!(user.columns[0].name, "host");
    assert_eq!(user.columns[1].name, "user");

    let db = sql(&mut session, "SHOW COLUMNS FROM mysql.db");
    assert_eq!(db.rows.len(), 22);
    assert_eq!(
        db.rows[0],
        vec![
            text("Host"),
            text("CHAR(255)"),
            text("NO"),
            text("PRI"),
            text(""),
            text(""),
            text(""),
        ]
    );
    assert_eq!(
        db.rows[3],
        vec![
            text("Select_priv"),
            text("VARCHAR(10)"),
            text("NO"),
            text(""),
            text("N"),
            text(""),
            text(""),
        ]
    );
    let procs = sql(&mut session, "SHOW COLUMNS FROM mysql.procs_priv");
    assert_eq!(procs.rows[5][3], text("MUL"));
    assert_eq!(procs.rows[7][4], text("CURRENT_TIMESTAMP()"));
    assert_eq!(
        sql(
            &mut session,
            "SELECT table_name,non_unique,index_name,seq_in_index,column_name FROM information_schema.statistics WHERE table_schema='mysql' AND table_name='procs_priv' ORDER BY non_unique,index_name,seq_in_index LIMIT 1"
        )
        .rows,
        vec![vec![
            text("procs_priv"),
            Cell::Int(0),
            text("PRIMARY"),
            Cell::Int(1),
            text("Host"),
        ]]
    );

    for (relation, columns) in [
        ("character_sets", 4),
        ("key_column_usage", 12),
        ("profiling", 18),
        ("triggers", 22),
        ("user_privileges", 4),
    ] {
        let reply = sql(
            &mut session,
            &format!("SELECT * FROM information_schema.{relation}"),
        );
        assert!(reply.rows.is_empty(), "{relation}");
        assert_eq!(reply.columns.len(), columns, "{relation}");
    }
    let key_usage = sql(
        &mut session,
        "SHOW COLUMNS FROM information_schema.key_column_usage",
    );
    assert_eq!(key_usage.rows[0][0], text("CONSTRAINT_CATALOG"));
    assert_eq!(key_usage.rows[7][0], text("ORDINAL_POSITION"));
    assert_eq!(key_usage.rows[7][1], text("INT UNSIGNED(32)"));
    let columns = sql(&mut session, "SHOW COLUMNS FROM information_schema.columns");
    assert_eq!(columns.rows[0][0], text("table_catalog"));
    assert_eq!(columns.rows[4][1], text("INT(0)"));
    assert_eq!(columns.rows[18][1], text("VARCHAR(31)"));
    assert_eq!(columns.rows[18][2], text("NO"));

    let data_key = sql(&mut session, "SHOW COLUMNS FROM mo_catalog.mo_data_key");
    assert_eq!(data_key.rows[0][1], text("BIGINT UNSIGNED(64)"));
    assert_eq!(data_key.rows[1][1], text("UUID(0)"));
    assert_eq!(data_key.rows[3][4], text("current_timestamp()"));
    assert_eq!(data_key.rows[4][4], text("current_timestamp()"));
    assert_eq!(
        sql(
            &mut session,
            "SELECT column_type FROM information_schema.columns WHERE table_schema='mo_catalog' AND table_name='mo_data_key' AND column_name='key_id'"
        )
        .rows,
        vec![vec![text("UUID(0)")]]
    );
    let partitions = sql(
        &mut session,
        "SHOW COLUMNS FROM information_schema.partitions",
    );
    assert_eq!(partitions.rows[5][1], text("SMALLINT UNSIGNED(16)"));
    assert_eq!(partitions.rows[12][1], text("BIGINT(0)"));
}

#[test]
fn empty_foreign_key_join_and_catalog_inventory_have_full_shape() {
    let fixture = Fixture::new();
    fixture
        .engine
        .as_ref()
        .unwrap()
        .create_tenant_namespace(1)
        .unwrap();
    let mut tenant = fixture
        .engine
        .as_ref()
        .unwrap()
        .session_for_tenant(1)
        .unwrap();
    let error = tenant
        .execute("SELECT * FROM mo_catalog.mo_pitr", &[], false)
        .unwrap_err();
    assert_eq!(error.code, 1146);

    let mut session = fixture.session();
    let join = sql(
        &mut session,
        "SELECT rc.constraint_schema,rc.constraint_name,rc.table_name,rc.referenced_table_name,rc.unique_constraint_name,rc.unique_constraint_schema,kcu.column_name FROM information_schema.referential_constraints rc JOIN information_schema.key_column_usage kcu ON rc.constraint_schema=kcu.constraint_schema AND rc.constraint_name=kcu.constraint_name AND rc.table_name=kcu.table_name WHERE rc.constraint_schema IN ('plat_content') ORDER BY kcu.constraint_schema,kcu.constraint_name,kcu.ordinal_position",
    );
    assert!(join.rows.is_empty());
    assert_eq!(join.columns.len(), 7);

    let expected = [
        "mo_account",
        "mo_branch_metadata",
        "mo_ccpr_dbs",
        "mo_ccpr_log",
        "mo_ccpr_tables",
        "mo_cdc_task",
        "mo_cdc_watermark",
        "mo_columns",
        "mo_data_key",
        "mo_database",
        "mo_feature_limit",
        "mo_feature_registry",
        "mo_foreign_keys",
        "mo_index_update",
        "mo_indexes",
        "mo_iscp_log",
        "mo_merge_settings",
        "mo_mysql_compatibility_mode",
        "mo_partition_metadata",
        "mo_partition_tables",
        "mo_pitr",
        "mo_pubs",
        "mo_role",
        "mo_role_grant",
        "mo_role_privs",
        "mo_role_rule",
        "mo_shards",
        "mo_shards_metadata",
        "mo_snapshots",
        "mo_stages",
        "mo_stored_procedure",
        "mo_subs",
        "mo_table_partitions",
        "mo_table_stats_alpha",
        "mo_tables",
        "mo_upgrade",
        "mo_upgrade_tenant",
        "mo_user",
        "mo_user_defined_function",
        "mo_user_grant",
        "mo_version",
    ];
    assert_eq!(
        sql(
            &mut session,
            "SELECT table_name FROM information_schema.tables WHERE table_schema='mo_catalog' AND table_type='BASE TABLE' ORDER BY table_name"
        )
        .rows,
        expected
            .into_iter()
            .map(|name| vec![text(name)])
            .collect::<Vec<_>>()
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT column_name,is_nullable,data_type,character_maximum_length,character_octet_length,column_type,column_key FROM information_schema.columns WHERE table_schema='mo_catalog' AND table_name='mo_tables' ORDER BY ordinal_position LIMIT 2"
        )
        .rows,
        vec![
            vec![
                text("rel_id"),
                text("YES"),
                text("BIGINT UNSIGNED"),
                Cell::Null,
                Cell::Null,
                text("BIGINT UNSIGNED(0)"),
                text(""),
            ],
            vec![
                text("relname"),
                text("YES"),
                text("VARCHAR"),
                Cell::Int(5000),
                Cell::Int(120000),
                text("VARCHAR(5000)"),
                text(""),
            ],
        ]
    );
    let tables = sql(&mut session, "SELECT * FROM mo_catalog.mo_tables");
    assert_eq!(tables.columns.len(), 19);
    assert!(tables.rows.iter().all(|row| row.len() == 19));
    let databases = sql(
        &mut session,
        "SELECT dat_id,datname,dat_catalog_name,dat_createsql,owner,creator,created_time,account_id,dat_type FROM mo_catalog.mo_database WHERE account_id=0 AND datname IN ('information_schema','mysql') ORDER BY datname",
    );
    assert_eq!(
        databases.rows,
        vec![
            vec![
                Cell::UInt(2),
                text("information_schema"),
                text("def"),
                text("create database information_schema;"),
                Cell::Null,
                Cell::Null,
                Cell::Null,
                Cell::Int(0),
                text(""),
            ],
            vec![
                Cell::UInt(3),
                text("mysql"),
                text("def"),
                text("create database mysql;"),
                Cell::Null,
                Cell::Null,
                Cell::Null,
                Cell::Int(0),
                text(""),
            ],
        ]
    );

    for relation in ["processlist", "keywords", "table_constraints"] {
        let error = session
            .execute(
                &format!("SELECT * FROM information_schema.{relation}"),
                &[],
                false,
            )
            .unwrap_err();
        assert_eq!(error.code, 1235, "{relation}");
    }
}

#[test]
fn information_schema_inventory_and_system_show_are_prepareable() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    let expected = [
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
            &mut session,
            "SELECT table_name,table_type FROM information_schema.tables WHERE table_schema='information_schema' ORDER BY table_name"
        )
        .rows,
        expected
            .into_iter()
            .map(|(name, kind)| vec![text(name), text(kind)])
            .collect::<Vec<_>>()
    );
    let prepared = session
        .execute("SHOW COLUMNS FROM mysql.db", &[], true)
        .unwrap();
    assert!(prepared.rows.is_empty());
    assert_eq!(prepared.columns.len(), 7);
    let prepared = session
        .execute("SELECT * FROM information_schema.processlist", &[], true)
        .unwrap();
    assert!(prepared.rows.is_empty());
    assert_eq!(prepared.columns.len(), 19);
}
