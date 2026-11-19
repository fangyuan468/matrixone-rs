mod common;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};
use redb::{Database, ReadableDatabase, ReadableTable, TableDefinition};
use serde_json::Value;
use std::collections::BTreeMap;

fn ddl(session: &mut mors_kernel::engine::Session, table: &str) -> String {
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
fn clone_copies_schema_rows_regular_fulltext_and_ivfflat_indexes() {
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
         body TEXT,title TEXT,embedding VECF32(3),\
         UNIQUE KEY u_code(code) COMMENT 'unique option',\
         KEY k_quantity(quantity) USING BTREE COMMENT 'ordinary option',\
         FULLTEXT INDEX ft_body(body),\
         FULLTEXT INDEX ft_title(title) WITH PARSER ngram COMMENT 'cjk option'\
         ) DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_general_ci",
    );
    sql(
        &mut session,
        "INSERT INTO origin(id,code,quantity,body,title,embedding) VALUES\
         (1,'one',10,'red apple','遠東兒童中文','[0,0,0]'),\
         (2,'two',20,'green apple','彩圖及照片','[0.1,0,0]'),\
         (3,'three',30,'ripe banana','遠東照片','[10,10,10]'),\
         (4,'four',40,'yellow pear','兒童彩圖','[10.1,10,10]')",
    );
    sql(
        &mut session,
        "CREATE INDEX embedding_ivf USING ivfflat ON origin(embedding) LISTS=2 OP_TYPE 'vector_l2_ops'",
    );
    sql(
        &mut session,
        "CREATE TABLE target_db.copy CLONE source_db.origin",
    );

    let source_ddl = ddl(&mut session, "origin");
    let target_ddl = ddl(&mut session, "target_db.copy");
    assert_eq!(target_ddl, source_ddl.replacen("`origin`", "`copy`", 1));
    let expected = sql(
        &mut session,
        "SELECT id,code,quantity,computed,body,title,embedding FROM origin ORDER BY id",
    )
    .rows;
    assert_eq!(
        sql(
            &mut session,
            "SELECT id,code,quantity,computed,body,title,embedding FROM target_db.copy ORDER BY id",
        )
        .rows,
        expected
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT id FROM target_db.copy WHERE quantity=20",
        )
        .rows,
        vec![vec![Cell::Int(2)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT id FROM target_db.copy WHERE MATCH(body) AGAINST('apple') ORDER BY id",
        )
        .rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT id FROM target_db.copy WHERE MATCH(title) AGAINST('彩圖') ORDER BY id",
        )
        .rows,
        vec![vec![Cell::Int(2)], vec![Cell::Int(4)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT id FROM target_db.copy ORDER BY l2_distance(embedding,'[0,0,0]') LIMIT 2",
        )
        .rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );
    assert_eq!(
        session
            .execute(
                "INSERT INTO target_db.copy(id,code) VALUES(5,'one')",
                &[],
                false,
            )
            .unwrap_err()
            .code,
        1062
    );

    drop(session);
    let schemas = catalog_schemas(&mut fixture);
    let source = &schemas["source_db.origin"];
    let target = &schemas["target_db.copy"];
    for field in ["id", "database_id", "primary_id", "sequence"] {
        assert_ne!(source[field], target[field], "shared {field}");
        assert!(target[field].is_number(), "missing target {field}");
    }
    for (source, target) in source["indexes"]
        .as_array()
        .unwrap()
        .iter()
        .zip(target["indexes"].as_array().unwrap())
    {
        assert_eq!(source["name"], target["name"]);
        assert_ne!(source["id"], target["id"]);
        if source["algorithm"] == "ivfflat" {
            assert_ne!(source["ivfflat_catalog_ids"], target["ivfflat_catalog_ids"]);
        }
    }

    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    sql(
        &mut session,
        "INSERT INTO source_db.origin(id,code,quantity) VALUES(5,'source-only',50)",
    );
    sql(
        &mut session,
        "INSERT INTO target_db.copy(code,quantity) VALUES('target-only',60)",
    );
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM source_db.origin").rows,
        vec![vec![Cell::Int(5)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM target_db.copy").rows,
        vec![vec![Cell::Int(5)]]
    );
    assert!(
        sql(
            &mut session,
            "SELECT code FROM target_db.copy WHERE code='source-only'"
        )
        .rows
        .is_empty()
    );
    assert!(
        sql(
            &mut session,
            "SELECT code FROM source_db.origin WHERE code='target-only'"
        )
        .rows
        .is_empty()
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT id FROM target_db.copy WHERE code='target-only'",
        )
        .rows,
        vec![vec![Cell::Int(10001)]]
    );
    sql(&mut session, "DROP TABLE source_db.origin");
    assert_eq!(
        sql(
            &mut session,
            "SELECT id FROM target_db.copy ORDER BY l2_distance(embedding,'[0,0,0]') LIMIT 2",
        )
        .rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );
}

#[test]
fn clone_resumes_after_the_source_auto_increment_allocation_block() {
    let fixture = Fixture::new();
    let mut session = fixture.session();

    sql(
        &mut session,
        "CREATE TABLE empty_src(id BIGINT AUTO_INCREMENT PRIMARY KEY,v INT)",
    );
    sql(&mut session, "CREATE TABLE empty_dst CLONE empty_src");
    sql(&mut session, "INSERT INTO empty_dst(v) VALUES(1)");
    sql(&mut session, "INSERT INTO empty_src(v) VALUES(1)");
    assert_eq!(
        sql(&mut session, "SELECT id FROM empty_dst").rows,
        vec![vec![Cell::Int(10001)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT id FROM empty_src").rows,
        vec![vec![Cell::Int(1)]]
    );

    sql(
        &mut session,
        "CREATE TABLE small_src(id BIGINT AUTO_INCREMENT PRIMARY KEY,v INT)",
    );
    sql(&mut session, "INSERT INTO small_src(v) VALUES(1),(2),(3)");
    sql(&mut session, "CREATE TABLE small_dst CLONE small_src");
    sql(&mut session, "INSERT INTO small_dst(v) VALUES(4)");
    assert_eq!(
        sql(&mut session, "SELECT id FROM small_dst WHERE v=4").rows,
        vec![vec![Cell::Int(10001)]]
    );

    sql(
        &mut session,
        "CREATE TABLE boundary_src(id BIGINT AUTO_INCREMENT PRIMARY KEY,v INT)",
    );
    sql(
        &mut session,
        "INSERT INTO boundary_src(id,v) VALUES(9999,9999)",
    );
    sql(
        &mut session,
        "CREATE TABLE boundary_9999 CLONE boundary_src",
    );
    sql(&mut session, "INSERT INTO boundary_9999(v) VALUES(1)");
    sql(
        &mut session,
        "INSERT INTO boundary_src(id,v) VALUES(10000,10000)",
    );
    sql(
        &mut session,
        "CREATE TABLE boundary_10000 CLONE boundary_src",
    );
    sql(&mut session, "INSERT INTO boundary_10000(v) VALUES(1)");
    sql(
        &mut session,
        "INSERT INTO boundary_src(id,v) VALUES(10001,10001)",
    );
    sql(
        &mut session,
        "CREATE TABLE boundary_10001 CLONE boundary_src",
    );
    sql(&mut session, "INSERT INTO boundary_10001(v) VALUES(1)");
    for table in ["boundary_9999", "boundary_10000", "boundary_10001"] {
        assert_eq!(
            sql(&mut session, &format!("SELECT id FROM {table} WHERE v=1")).rows,
            vec![vec![Cell::Int(20001)]],
            "{table}"
        );
    }

    sql(
        &mut session,
        "CREATE TABLE t1(a INT AUTO_INCREMENT,b INT,PRIMARY KEY(a))",
    );
    sql(&mut session, "INSERT INTO t1(b) VALUES(1),(2)");
    sql(&mut session, "INSERT INTO t1(a,b) VALUES(20,20),(21,21)");
    sql(&mut session, "INSERT INTO t1(b) VALUES(20000),(20001)");
    sql(&mut session, "INSERT INTO t1(a,b) VALUES(40000,40000)");
    sql(&mut session, "CREATE TABLE t2 CLONE t1");
    sql(&mut session, "INSERT INTO t2(b) VALUES(3),(4)");
    sql(&mut session, "CREATE TABLE t3 CLONE t2");
    sql(&mut session, "INSERT INTO t3(b) VALUES(7),(8)");
    sql(&mut session, "INSERT INTO t3(b) VALUES(9),(10)");
    assert_eq!(
        sql(
            &mut session,
            "SELECT a,b FROM t2 WHERE b IN(3,4) ORDER BY a"
        )
        .rows,
        vec![
            vec![Cell::Int(50001), Cell::Int(3)],
            vec![Cell::Int(50002), Cell::Int(4)]
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT a,b FROM t3 WHERE b IN(7,8,9,10) ORDER BY a",
        )
        .rows,
        vec![
            vec![Cell::Int(60001), Cell::Int(7)],
            vec![Cell::Int(60002), Cell::Int(8)],
            vec![Cell::Int(60003), Cell::Int(9)],
            vec![Cell::Int(60004), Cell::Int(10)],
        ]
    );

    sql(
        &mut session,
        "CREATE TABLE multi_auto(\
         a INT AUTO_INCREMENT,b INT AUTO_INCREMENT,PRIMARY KEY(a),UNIQUE KEY(b))",
    );
    sql(&mut session, "INSERT INTO multi_auto(a) VALUES(100)");
    sql(
        &mut session,
        "INSERT INTO multi_auto(a,b) VALUES(200,20000)",
    );
    sql(&mut session, "CREATE TABLE multi_copy CLONE multi_auto");
    sql(&mut session, "INSERT INTO multi_copy(a) VALUES(300)");
    sql(&mut session, "INSERT INTO multi_copy(b) VALUES(40000)");
    assert_eq!(
        sql(&mut session, "SELECT a,b FROM multi_copy ORDER BY a").rows,
        vec![
            vec![Cell::Int(100), Cell::Int(1)],
            vec![Cell::Int(200), Cell::Int(20000)],
            vec![Cell::Int(300), Cell::Int(30001)],
            vec![Cell::Int(10001), Cell::Int(40000)],
        ]
    );
}

#[test]
fn clone_uses_the_transaction_snapshot_and_rolls_back_atomically() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    let mut other = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE origin(id INT PRIMARY KEY,v INT UNIQUE)",
    );
    sql(&mut session, "INSERT INTO origin VALUES(1,10)");

    sql(&mut session, "BEGIN");
    sql(&mut session, "INSERT INTO origin VALUES(2,20)");
    sql(&mut session, "CREATE TABLE rolled_back CLONE origin");
    assert_eq!(
        sql(&mut session, "SELECT * FROM rolled_back ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(10)],
            vec![Cell::Int(2), Cell::Int(20)]
        ]
    );
    sql(&mut session, "ROLLBACK");
    assert_eq!(
        session
            .execute("SELECT * FROM rolled_back", &[], false)
            .unwrap_err()
            .code,
        1146
    );
    assert_eq!(
        sql(&mut session, "SELECT * FROM origin ORDER BY id").rows,
        vec![vec![Cell::Int(1), Cell::Int(10)]]
    );

    sql(&mut session, "BEGIN");
    sql(&mut session, "CREATE TABLE committed CLONE origin");
    assert!(
        other
            .execute("SELECT * FROM committed", &[], false)
            .is_err()
    );
    sql(&mut session, "COMMIT");
    assert_eq!(
        sql(&mut other, "SELECT * FROM committed").rows,
        vec![vec![Cell::Int(1), Cell::Int(10)]]
    );

    sql(
        &mut session,
        "CREATE TABLE staging(id INT PRIMARY KEY,v INT UNIQUE)",
    );
    sql(&mut session, "INSERT INTO staging VALUES(7,70)");
    sql(&mut session, "BEGIN");
    sql(&mut session, "DROP TABLE committed");
    sql(&mut session, "CREATE TABLE committed CLONE staging");
    assert_eq!(
        sql(&mut session, "SELECT * FROM committed").rows,
        vec![vec![Cell::Int(7), Cell::Int(70)]]
    );
    sql(&mut session, "ROLLBACK");
    assert_eq!(
        sql(&mut session, "SELECT * FROM committed").rows,
        vec![vec![Cell::Int(1), Cell::Int(10)]]
    );

    sql(&mut session, "BEGIN");
    sql(&mut session, "DROP TABLE committed");
    sql(&mut session, "CREATE TABLE committed CLONE staging");
    sql(&mut session, "COMMIT");
    sql(&mut session, "INSERT INTO staging VALUES(8,80)");
    sql(&mut session, "INSERT INTO committed VALUES(9,90)");
    assert_eq!(
        sql(&mut session, "SELECT * FROM staging ORDER BY id").rows,
        vec![
            vec![Cell::Int(7), Cell::Int(70)],
            vec![Cell::Int(8), Cell::Int(80)]
        ]
    );
    assert_eq!(
        sql(&mut session, "SELECT * FROM committed ORDER BY id").rows,
        vec![
            vec![Cell::Int(7), Cell::Int(70)],
            vec![Cell::Int(9), Cell::Int(90)]
        ]
    );
}

#[test]
fn clone_supports_temporary_tables_execute_time_snapshots_and_reference_privileges() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TEMPORARY TABLE temp_origin(id INT PRIMARY KEY,v INT UNIQUE)",
    );
    sql(&mut session, "INSERT INTO temp_origin VALUES(1,10),(2,20)");
    sql(
        &mut session,
        "CREATE TABLE persistent_copy CLONE temp_origin",
    );
    assert_eq!(
        sql(&mut session, "SELECT * FROM persistent_copy ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(10)],
            vec![Cell::Int(2), Cell::Int(20)]
        ]
    );
    sql(
        &mut session,
        "CREATE TEMPORARY TABLE temp_copy CLONE persistent_copy",
    );
    assert_eq!(
        sql(&mut session, "SELECT * FROM temp_copy ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(10)],
            vec![Cell::Int(2), Cell::Int(20)]
        ]
    );

    sql(
        &mut session,
        "PREPARE make_clone FROM 'CREATE TABLE prepared_copy CLONE persistent_copy'",
    );
    sql(&mut session, "INSERT INTO persistent_copy VALUES(3,30)");
    sql(&mut session, "EXECUTE make_clone");
    sql(&mut session, "DEALLOCATE PREPARE make_clone");
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM prepared_copy").rows,
        vec![vec![Cell::Int(3)]]
    );
    for statement in [
        "CREATE TABLE bad(id INT) CLONE persistent_copy",
        "CREATE TABLE bad CLONE persistent_copy AS SELECT * FROM persistent_copy",
        "CREATE TABLE bad LIKE persistent_copy CLONE persistent_copy",
    ] {
        assert!(
            session.execute(statement, &[], false).is_err(),
            "{statement}"
        );
    }

    for statement in [
        "CREATE ROLE clone_role",
        "CREATE USER clone_actor IDENTIFIED BY 'synthetic' DEFAULT ROLE clone_role",
    ] {
        sql(&mut session, statement);
    }
    let identity = engine
        .internal_account_user("sys", "clone_actor", None)
        .unwrap()
        .unwrap()
        .session;
    let mut actor = engine.session_for_user(identity).unwrap();
    sql(
        &mut actor,
        "CREATE TABLE actor_copy CLONE default.persistent_copy",
    );
    assert_eq!(
        sql(&mut actor, "SELECT COUNT(*) FROM actor_copy").rows,
        vec![vec![Cell::Int(3)]]
    );
    assert!(
        actor
            .execute("SELECT * FROM default.persistent_copy", &[], false)
            .is_err()
    );
}

#[test]
fn clone_copies_two_hundred_thousand_rows_and_their_secondary_index() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE large(a INT,KEY k_a(a))");
    sql(
        &mut session,
        "INSERT INTO large SELECT * FROM generate_series(200000)g",
    );
    sql(&mut session, "CREATE TABLE large_copy CLONE large");
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM large_copy").rows,
        vec![vec![Cell::Int(200000)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT a FROM large_copy WHERE a=199999").rows,
        vec![vec![Cell::Int(199999)]]
    );
    sql(&mut session, "INSERT INTO large VALUES(200001)");
    sql(&mut session, "DROP TABLE large");
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM large_copy").rows,
        vec![vec![Cell::Int(200000)]]
    );
}
