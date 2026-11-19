mod common;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine, Session};
use redb::{Database, ReadableDatabase, ReadableTable, TableDefinition};
use serde_json::Value;
use std::collections::BTreeMap;

fn text(value: &str) -> Cell {
    Cell::Text(value.into())
}

fn ddl(session: &mut Session, table: &str) -> String {
    match sql(session, &format!("SHOW CREATE TABLE {table}"))
        .rows
        .remove(0)
        .remove(1)
    {
        Cell::Text(ddl) => ddl,
        value => panic!("unexpected SHOW CREATE value: {value:?}"),
    }
}

fn catalog_schemas(fixture: &mut Fixture) -> BTreeMap<String, Value> {
    const CATALOG: TableDefinition<&str, &[u8]> = TableDefinition::new("catalog_v1");
    fixture.engine.take();
    let database = Database::open(fixture.path.join("mors.redb")).unwrap();
    let transaction = database.begin_read().unwrap();
    let catalog = transaction.open_table(CATALOG).unwrap();
    catalog
        .iter()
        .unwrap()
        .map(|entry| {
            let (key, value) = entry.unwrap();
            (
                key.value().to_owned(),
                serde_json::from_slice(value.value()).unwrap(),
            )
        })
        .collect()
}

#[test]
fn like_clones_schema_fulltext_indexes_and_allocates_independent_identities() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE DATABASE source_db");
    sql(&mut session, "CREATE DATABASE target_db");
    sql(&mut session, "USE source_db");
    sql(
        &mut session,
        "CREATE TABLE origin(\
         id BIGINT AUTO_INCREMENT PRIMARY KEY,\
         code VARCHAR(20) COMMENT 'code column',\
         quantity INT NOT NULL DEFAULT 7,computed INT DEFAULT (1+2),\
         body TEXT,title TEXT,\
         changed_at TIMESTAMP(3) DEFAULT CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP,\
         UNIQUE KEY u_code(code) COMMENT 'unique option',\
         KEY k_quantity(quantity) USING BTREE COMMENT 'ordinary option',\
         FULLTEXT INDEX ft_body(body),\
         FULLTEXT INDEX ft_title(title) WITH PARSER ngram COMMENT 'cjk option'\
         ) DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_general_ci",
    );
    sql(
        &mut session,
        "INSERT INTO origin(id,code,quantity,body,title) VALUES(100,'source',8,'red apple','遠東兒童中文')",
    );
    sql(
        &mut session,
        "CREATE TABLE target_db.copy LIKE source_db.origin",
    );
    assert!(
        sql(&mut session, "SELECT * FROM target_db.copy")
            .rows
            .is_empty()
    );
    let source_ddl = ddl(&mut session, "origin");
    let target_ddl = ddl(&mut session, "target_db.copy");
    assert_eq!(target_ddl, source_ddl.replacen("`origin`", "`copy`", 1));
    for expected in [
        "DEFAULT 7",
        "ON UPDATE current_timestamp",
        "UNIQUE KEY `u_code` (`code`) COMMENT 'unique option'",
        "KEY `k_quantity` USING btree (`quantity`) COMMENT 'ordinary option'",
        "FULLTEXT `ft_body`(`body`)",
        "FULLTEXT `ft_title`(`title`) WITH PARSER ngram COMMENT 'cjk option'",
    ] {
        assert!(
            target_ddl.contains(expected),
            "missing {expected:?}: {target_ddl}"
        );
    }

    drop(session);
    let schemas = catalog_schemas(&mut fixture);
    let source = &schemas["source_db.origin"];
    let target = &schemas["target_db.copy"];
    for field in ["id", "database_id", "primary_id", "sequence"] {
        assert_ne!(source[field], target[field], "shared {field}");
        assert!(target[field].is_number(), "missing target {field}");
    }
    let source_indexes = source["indexes"].as_array().unwrap();
    let target_indexes = target["indexes"].as_array().unwrap();
    assert_eq!(source_indexes.len(), 4);
    assert_eq!(target_indexes.len(), 4);
    for (source, target) in source_indexes.iter().zip(target_indexes) {
        assert_eq!(source["name"], target["name"]);
        assert_ne!(source["id"], target["id"]);
        assert!(target["id"].is_number());
    }
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();

    sql(
        &mut session,
        "INSERT INTO target_db.copy(code,body,title) VALUES('target','green apple','彩圖及照片')",
    );
    let inserted = sql(
        &mut session,
        "SELECT id,quantity,computed,code FROM target_db.copy",
    )
    .rows
    .remove(0);
    assert_eq!(
        inserted,
        vec![Cell::Int(1), Cell::Int(7), Cell::Int(3), text("target")]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT id FROM target_db.copy WHERE MATCH(body) AGAINST('apple')",
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT id FROM target_db.copy WHERE MATCH(title) AGAINST('彩圖')",
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        session
            .execute(
                "INSERT INTO target_db.copy(code) VALUES('target')",
                &[],
                false,
            )
            .unwrap_err()
            .code,
        1062
    );
    sql(
        &mut session,
        "INSERT INTO source_db.origin(id,code) VALUES(101,'target')",
    );
    sql(&mut session, "DROP INDEX k_quantity ON target_db.copy");
    assert!(
        sql(&mut session, "SHOW INDEX FROM source_db.origin")
            .rows
            .iter()
            .any(|row| row[2] == text("k_quantity"))
    );
    sql(
        &mut session,
        "ALTER TABLE source_db.origin ADD COLUMN source_only INT",
    );
    assert!(
        session
            .execute("SELECT source_only FROM target_db.copy", &[], false)
            .is_err()
    );
    sql(&mut session, "DROP TABLE source_db.origin");
    assert_eq!(
        sql(&mut session, "SELECT id FROM target_db.copy").rows,
        vec![vec![Cell::Int(1)]]
    );

    drop(session);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    assert_eq!(
        sql(
            &mut session,
            "SELECT id FROM target_db.copy WHERE MATCH(body) AGAINST('apple')",
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
}

#[test]
fn like_uses_execute_time_schema_transaction_snapshot_and_temporary_owner() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE origin(id INT PRIMARY KEY,value INT UNIQUE)",
    );
    sql(&mut session, "INSERT INTO origin VALUES(1,10)");
    sql(
        &mut session,
        "PREPARE make_copy FROM 'CREATE TABLE prepared_copy LIKE origin'",
    );
    sql(
        &mut session,
        "ALTER TABLE origin ADD COLUMN note VARCHAR(12) DEFAULT 'new'",
    );
    sql(&mut session, "EXECUTE make_copy");
    sql(&mut session, "DEALLOCATE PREPARE make_copy");
    assert!(ddl(&mut session, "prepared_copy").contains("`note` varchar(12) DEFAULT 'new'"));
    assert!(
        sql(&mut session, "SELECT * FROM prepared_copy")
            .rows
            .is_empty()
    );

    sql(&mut session, "BEGIN");
    sql(&mut session, "ALTER TABLE origin ADD COLUMN tx_only INT");
    sql(&mut session, "CREATE TABLE rolled_copy LIKE origin");
    assert!(ddl(&mut session, "rolled_copy").contains("tx_only"));
    sql(&mut session, "ROLLBACK");
    assert_eq!(
        session
            .execute("SELECT * FROM rolled_copy", &[], false)
            .unwrap_err()
            .code,
        1146
    );
    assert!(
        session
            .execute("SELECT tx_only FROM origin", &[], false)
            .is_err()
    );
    sql(&mut session, "BEGIN");
    sql(&mut session, "CREATE TABLE committed_copy LIKE origin");
    sql(&mut session, "COMMIT");
    assert!(
        sql(&mut session, "SELECT * FROM committed_copy")
            .rows
            .is_empty()
    );

    assert_eq!(
        session
            .execute("CREATE TABLE origin LIKE origin", &[], false)
            .unwrap_err()
            .code,
        1050
    );
    let before = ddl(&mut session, "origin");
    sql(
        &mut session,
        "CREATE TABLE IF NOT EXISTS origin LIKE origin",
    );
    assert_eq!(ddl(&mut session, "origin"), before);
    assert_eq!(
        session
            .execute("CREATE TABLE missing_copy LIKE absent", &[], false)
            .unwrap_err()
            .code,
        1146
    );
    sql(
        &mut session,
        "CREATE VIEW origin_view AS SELECT * FROM origin",
    );
    let error = session
        .execute("CREATE TABLE view_copy LIKE origin_view", &[], false)
        .unwrap_err();
    assert_eq!(error.code, 20101);
    assert!(error.message.contains("is not BASE TABLE"));
    assert_eq!(
        session
            .execute(
                "CREATE TABLE system_copy LIKE mo_catalog.mo_tables",
                &[],
                false
            )
            .unwrap_err()
            .code,
        20101
    );

    sql(
        &mut session,
        "CREATE TEMPORARY TABLE temp_origin(id INT PRIMARY KEY,value INT,UNIQUE KEY u_value(value))",
    );
    sql(&mut session, "INSERT INTO temp_origin VALUES(1,10)");
    sql(
        &mut session,
        "CREATE TABLE persistent_copy LIKE temp_origin",
    );
    assert!(ddl(&mut session, "persistent_copy").starts_with("CREATE TABLE"));
    assert!(
        sql(&mut session, "SELECT * FROM persistent_copy")
            .rows
            .is_empty()
    );
    sql(&mut session, "INSERT INTO persistent_copy VALUES(2,10)");
    assert_eq!(
        session
            .execute("INSERT INTO persistent_copy VALUES(3,10)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    sql(&mut session, "DROP TABLE temp_origin");
    assert_eq!(
        sql(&mut session, "SELECT id FROM persistent_copy").rows,
        vec![vec![Cell::Int(2)]]
    );
    sql(
        &mut session,
        "CREATE TEMPORARY TABLE temp_copy LIKE persistent_copy",
    );
    assert!(ddl(&mut session, "temp_copy").starts_with("CREATE TEMPORARY TABLE"));
    assert!(sql(&mut session, "SELECT * FROM temp_copy").rows.is_empty());
}

#[test]
fn like_resets_stable_sequence_slots_and_starts_a_fresh_counter() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE origin(value INT,id BIGINT AUTO_INCREMENT PRIMARY KEY)",
    );
    sql(
        &mut session,
        "ALTER TABLE origin ADD COLUMN leading INT FIRST",
    );
    sql(
        &mut session,
        "INSERT INTO origin(leading,value,id) VALUES(1,5,50)",
    );
    sql(&mut session, "CREATE TABLE copy LIKE origin");
    sql(&mut session, "INSERT INTO copy(leading,value) VALUES(2,6)");
    sql(
        &mut session,
        "INSERT INTO origin(leading,value) VALUES(3,7)",
    );
    assert_eq!(
        sql(&mut session, "SELECT leading,value,id FROM copy").rows,
        vec![vec![Cell::Int(2), Cell::Int(6), Cell::Int(1)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT leading,value,id FROM origin ORDER BY id"
        )
        .rows,
        vec![
            vec![Cell::Int(1), Cell::Int(5), Cell::Int(50)],
            vec![Cell::Int(3), Cell::Int(7), Cell::Int(51)],
        ]
    );

    drop(session);
    let schemas = catalog_schemas(&mut fixture);
    let source_auto = schemas["default.origin"]["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|field| field["auto_increment"] == true)
        .unwrap();
    let target_auto = schemas["default.copy"]["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|field| field["auto_increment"] == true)
        .unwrap();
    assert_eq!(source_auto["sequence_slot"], 1);
    assert!(target_auto.get("sequence_slot").is_none());
    assert_ne!(
        schemas["default.origin"]["sequence"],
        schemas["default.copy"]["sequence"]
    );
    assert_ne!(
        schemas["default.origin"]["id"],
        schemas["default.copy"]["id"]
    );
    assert_ne!(
        schemas["default.origin"]["primary_id"],
        schemas["default.copy"]["primary_id"]
    );
}

#[test]
fn like_requires_target_create_without_adding_source_select_privilege() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = fixture.session();
    for statement in [
        "CREATE DATABASE source_db",
        "CREATE DATABASE target_db",
        "CREATE TABLE source_db.origin(id INT PRIMARY KEY,value INT UNIQUE)",
        "INSERT INTO source_db.origin VALUES(1,10)",
        "CREATE ROLE creator",
        "CREATE USER actor IDENTIFIED BY 'synthetic' DEFAULT ROLE creator",
        "GRANT CREATE TABLE ON DATABASE target_db TO creator",
    ] {
        sql(&mut admin, statement);
    }
    let identity = engine
        .internal_account_user("sys", "actor", None)
        .unwrap()
        .unwrap()
        .session;
    let mut actor = engine.session_for_user(identity).unwrap();
    sql(
        &mut actor,
        "CREATE TABLE target_db.copy LIKE source_db.origin",
    );
    assert!(
        actor
            .execute("SELECT * FROM source_db.origin", &[], false)
            .is_err()
    );
    // The target creator owns the new table; no privilege on the source is granted.
    assert!(
        sql(&mut actor, "SELECT * FROM target_db.copy")
            .rows
            .is_empty()
    );
    assert!(
        sql(&mut admin, "SELECT * FROM target_db.copy")
            .rows
            .is_empty()
    );
    sql(
        &mut admin,
        "REVOKE CREATE TABLE ON DATABASE target_db FROM creator",
    );
    assert!(
        actor
            .execute(
                "CREATE TABLE target_db.denied LIKE source_db.origin",
                &[],
                false
            )
            .is_err()
    );
    for statement in [
        "CREATE TABLE target_db.bad(id INT) LIKE source_db.origin",
        "CREATE TABLE target_db.bad LIKE source_db.origin AS SELECT * FROM source_db.origin",
    ] {
        assert!(admin.execute(statement, &[], false).is_err(), "{statement}");
    }
}
