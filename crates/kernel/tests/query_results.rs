mod common;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine, Reply, Session};
use redb::{Database, ReadableDatabase, ReadableTable, TableDefinition};

const FORMAT: TableDefinition<&str, u64> = TableDefinition::new("query_result_format");
const RECORDS: TableDefinition<&str, &[u8]> = TableDefinition::new("query_result_records_v1");
const SETTINGS: TableDefinition<u64, &[u8]> = TableDefinition::new("query_result_settings_v1");

fn query_id(session: &mut Session, offset: i64) -> String {
    let reply = sql(session, &format!("SELECT last_query_id({offset})"));
    match &reply.rows[0][0] {
        Cell::Text(value) => value.clone(),
        other => panic!("unexpected query ID: {other:?}"),
    }
}

fn scan(session: &mut Session, id: &str) -> Reply {
    sql(session, &format!("SELECT * FROM result_scan('{id}') AS t"))
}

#[test]
fn matrixflow_saved_result_round_trip_and_composition() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    assert_eq!(
        sql(&mut session, "SELECT last_query_id()").rows,
        vec![vec![Cell::Null]]
    );
    for statement in [
        "CREATE TABLE sales(region VARCHAR(20), amount INT)",
        "INSERT INTO sales VALUES ('east', 10), ('west', 20), ('north', 30)",
        "SET save_query_result = ON",
    ] {
        sql(&mut session, statement);
    }
    assert_eq!(
        sql(&mut session, "SELECT @@save_query_result").rows,
        vec![vec![Cell::Int(1)]]
    );
    let original = sql(
        &mut session,
        "/* save_result */ SELECT region AS Region, amount AS Amount FROM sales ORDER BY amount",
    );
    assert_eq!(original.columns[0].name, "Region");
    let id = query_id(&mut session, -1);
    assert_eq!(id.len(), 36);

    let page = sql(
        &mut session,
        &format!("SELECT * FROM result_scan('{id}') AS t LIMIT 1 OFFSET 1"),
    );
    assert_eq!(page.columns[0].name, "region");
    assert_eq!(page.columns[1].name, "amount");
    assert_eq!(
        page.rows,
        vec![vec![Cell::Text("west".into()), Cell::Int(20)]]
    );

    let joined = sql(
        &mut session,
        &format!(
            "SELECT s.amount FROM result_scan('{id}') AS saved JOIN sales AS s ON saved.region = s.region WHERE saved.amount >= 20 ORDER BY s.amount"
        ),
    );
    assert_eq!(joined.rows, vec![vec![Cell::Int(20)], vec![Cell::Int(30)]]);

    let metadata = sql(
        &mut session,
        &format!(
            "SELECT query_id, savedRowCount, queryRowCount, tables FROM meta_scan('{id}') AS t"
        ),
    );
    assert_eq!(metadata.columns.len(), 4);
    assert_eq!(
        metadata.rows,
        vec![vec![
            Cell::Text(id.clone()),
            Cell::UInt(3),
            Cell::UInt(3),
            Cell::Text("sales".into()),
        ]]
    );
    let all_metadata = sql(
        &mut session,
        &format!("SELECT * FROM meta_scan('{id}') AS t"),
    );
    assert_eq!(all_metadata.columns.len(), 13);

    assert!(
        session
            .execute("SELECT count(*) FROM result_scan(?)", &[], true)
            .unwrap_err()
            .message
            .contains("invalid argument of result_scan")
    );
    let prepared = session
        .execute("SELECT count(*) FROM meta_scan(?)", &[], true)
        .unwrap();
    assert_eq!(prepared.parameters, 1);
    assert_eq!(
        session
            .execute(
                "SELECT count(*) FROM meta_scan(?)",
                &[Cell::Text(id)],
                false
            )
            .unwrap()
            .rows,
        vec![vec![Cell::Int(1)]]
    );
}

#[test]
fn limits_history_transactions_and_reopen_preserve_saved_results() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut session = engine.session();
    for statement in [
        "CREATE TABLE numbers(n INT)",
        "INSERT INTO numbers VALUES (1), (2)",
        "SET GLOBAL save_query_result = ON",
        "SET save_query_result = ON",
        "BEGIN",
        "INSERT INTO numbers VALUES (3)",
        "/* save_result */ SELECT n FROM numbers ORDER BY n",
    ] {
        sql(&mut session, statement);
    }
    let id = query_id(&mut session, -1);
    sql(&mut session, "ROLLBACK");
    assert_eq!(scan(&mut session, &id).rows.len(), 3);

    sql(&mut session, "SET query_result_maxsize = 0");
    sql(
        &mut session,
        "/* save_result */ SELECT n FROM numbers ORDER BY n",
    );
    let empty_id = query_id(&mut session, -1);
    let metadata = sql(
        &mut session,
        &format!(
            "SELECT result_path, result_size, savedRowCount, queryRowCount FROM meta_scan('{empty_id}')"
        ),
    );
    assert_eq!(
        metadata.rows,
        vec![vec![
            Cell::Text(String::new()),
            Cell::Float(0.0),
            Cell::UInt(0),
            Cell::UInt(2)
        ]]
    );
    assert_eq!(
        session
            .execute(
                &format!("SELECT * FROM result_scan('{empty_id}')"),
                &[],
                false
            )
            .unwrap_err()
            .message,
        "invalid input: empty query result"
    );
}

#[test]
fn disabled_expired_and_unknown_results_fail_explicitly() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "SET save_query_result = ON");
    sql(&mut session, "/* save_result */ SELECT 7 AS n");
    let id = query_id(&mut session, -1);
    sql(&mut session, "SET save_query_result = OFF");
    assert_eq!(
        session
            .execute(&format!("SELECT * FROM result_scan('{id}')"), &[], false)
            .unwrap_err()
            .message,
        "no configure: save query result"
    );
    sql(&mut session, "SET save_query_result = ON");
    assert!(
        session
            .execute(
                "SELECT * FROM result_scan('d8fb97e7-e30e-11ed-8d80-d6aeb943c8b4')",
                &[],
                false,
            )
            .unwrap_err()
            .message
            .contains("not found")
    );
    sql(&mut session, "SET query_result_timeout = 0");
    sql(&mut session, "/* save_result */ SELECT 8 AS n");
    let expired = query_id(&mut session, -1);
    assert!(
        session
            .execute(
                &format!("SELECT * FROM result_scan('{expired}')"),
                &[],
                false
            )
            .unwrap_err()
            .message
            .contains("not found")
    );
}

#[test]
fn tenant_isolation_drop_and_sidecar_reopen() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut system = engine.session();
    sql(
        &mut system,
        "CREATE ACCOUNT saved ADMIN_NAME admin IDENTIFIED BY 'synthetic'",
    );
    let tenant = engine
        .internal_account_admin("saved", "admin")
        .unwrap()
        .unwrap()
        .tenant;
    let mut account = engine.session_for_tenant(tenant).unwrap();
    sql(&mut account, "SET GLOBAL save_query_result = ON");
    sql(&mut account, "SET save_query_result = ON");
    sql(&mut account, "/* save_result */ SELECT 42 AS answer");
    let id = query_id(&mut account, -1);
    sql(&mut system, "SET save_query_result = ON");
    assert!(
        system
            .execute(&format!("SELECT * FROM result_scan('{id}')"), &[], false)
            .unwrap_err()
            .message
            .contains("not found")
    );

    drop(account);
    drop(system);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    let mut account = engine.session_for_tenant(tenant).unwrap();
    assert_eq!(
        sql(&mut account, "SELECT @@save_query_result").rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(scan(&mut account, &id).rows, vec![vec![Cell::Int(42)]]);

    let mut system = engine.session();
    sql(&mut system, "DROP ACCOUNT saved");
    assert_eq!(
        account
            .execute("SET GLOBAL save_query_result = OFF", &[], false)
            .unwrap_err()
            .message,
        "unknown tenant namespace"
    );
    drop((account, system));
    assert_eq!(
        std::sync::Arc::strong_count(fixture.engine.as_ref().unwrap()),
        1
    );
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    // Reopen once to exercise orphan cleanup, then close before inspecting the sidecar directly.
    fixture.engine.take();
    let db = Database::open(fixture.path.join("query_results.redb")).unwrap();
    let tx = db.begin_read().unwrap();
    assert_eq!(tx.open_table(RECORDS).unwrap().iter().unwrap().count(), 0);
}

#[test]
fn show_duplicate_columns_unmarked_select_and_history_boundaries() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE left_values(s1 INT)",
        "CREATE TABLE right_values(s1 INT)",
        "INSERT INTO left_values VALUES (1)",
        "INSERT INTO right_values VALUES (1)",
        "SET save_query_result = ON",
        "/* save_result */ SELECT * FROM left_values JOIN right_values ON left_values.s1 = right_values.s1",
    ] {
        sql(&mut session, statement);
    }
    let id = query_id(&mut session, -1);
    let reply = scan(&mut session, &id);
    assert_eq!(
        reply
            .columns
            .iter()
            .map(|column| column.name.as_str())
            .collect::<Vec<_>>(),
        ["s1_0", "s1_1"]
    );
    assert_eq!(reply.rows, vec![vec![Cell::Int(1), Cell::Int(1)]]);

    let shown = sql(&mut session, "SHOW TABLES");
    let show_id = query_id(&mut session, -1);
    let saved_show = scan(&mut session, &show_id);
    assert_eq!(saved_show.rows, shown.rows);
    assert_eq!(
        saved_show.columns[0].name,
        shown.columns[0].name.to_ascii_lowercase()
    );

    sql(&mut session, "SELECT 99 AS not_saved");
    let unsaved = query_id(&mut session, -1);
    assert!(
        session
            .execute(
                &format!("SELECT * FROM result_scan('{unsaved}')"),
                &[],
                false
            )
            .unwrap_err()
            .message
            .contains("not found")
    );
    for _ in 0..12 {
        sql(&mut session, "SELECT last_query_id()");
    }
    assert_eq!(query_id(&mut session, -11).len(), 36);
    assert_eq!(
        session
            .execute("SELECT last_query_id(-12)", &[], false)
            .unwrap_err()
            .message,
        "invalid input: index out of range: -12"
    );
}

#[test]
fn current_role_is_rechecked_and_metadata_requires_the_saving_role() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE TABLE permitted(n INT)",
        "CREATE TABLE denied(n INT)",
        "INSERT INTO permitted VALUES (1)",
        "INSERT INTO denied VALUES (2)",
        "CREATE ROLE saving_role,other_role",
        "CREATE USER reader IDENTIFIED BY 'synthetic' DEFAULT ROLE saving_role",
        "GRANT other_role TO reader",
        "GRANT SELECT ON TABLE default.permitted TO saving_role",
        "GRANT SELECT ON TABLE default.denied TO saving_role",
        "GRANT SELECT ON TABLE default.permitted TO other_role",
    ] {
        sql(&mut admin, statement);
    }
    let identity = engine
        .internal_account_user("sys", "reader", None)
        .unwrap()
        .unwrap()
        .session;
    let mut reader = engine.session_for_user(identity).unwrap();
    assert!(
        reader
            .execute("SET GLOBAL save_query_result = ON", &[], false)
            .is_err()
    );
    sql(&mut reader, "SET save_query_result = ON");
    sql(&mut reader, "/* save_result */ SELECT n FROM permitted");
    let permitted = query_id(&mut reader, -1);
    sql(&mut reader, "/* save_result */ SELECT n FROM denied");
    let denied = query_id(&mut reader, -1);
    sql(
        &mut reader,
        &format!("/* save_result */ SELECT n FROM result_scan('{denied}') AS saved"),
    );
    let nested_denied = query_id(&mut reader, -1);

    sql(&mut reader, "SET ROLE other_role");
    assert_eq!(scan(&mut reader, &permitted).rows, vec![vec![Cell::Int(1)]]);
    assert!(
        reader
            .execute(
                &format!("SELECT * FROM result_scan('{denied}')"),
                &[],
                false
            )
            .is_err()
    );
    assert!(
        reader
            .execute(
                &format!("SELECT * FROM result_scan('{nested_denied}')"),
                &[],
                false
            )
            .is_err()
    );
    assert!(
        reader
            .execute(
                &format!("SELECT * FROM meta_scan('{permitted}')"),
                &[],
                false
            )
            .is_err()
    );

    sql(
        &mut admin,
        "REVOKE SELECT ON TABLE default.permitted FROM other_role",
    );
    assert!(
        reader
            .execute(
                &format!("SELECT * FROM result_scan('{permitted}')"),
                &[],
                false
            )
            .is_err()
    );
    sql(&mut reader, "SET ROLE saving_role");
    assert_eq!(scan(&mut reader, &permitted).rows, vec![vec![Cell::Int(1)]]);
    assert_eq!(
        scan(&mut reader, &nested_denied).rows,
        vec![vec![Cell::Int(2)]]
    );
    assert_eq!(
        sql(
            &mut reader,
            &format!("SELECT count(*) FROM meta_scan('{permitted}')")
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
}

#[test]
fn leading_comments_preserve_query_result_variable_dispatch() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "/* cloud_nonuser */ SET GLOBAL save_query_result = ON",
    );
    assert_eq!(
        sql(&mut session, "SELECT @@global.save_query_result").rows,
        vec![vec![Cell::Int(1)]]
    );
    let error = session
        .execute(
            "SET /* hidden */ GLOBAL save_query_result = OFF",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!(error.code, 1235);
    assert_eq!(
        sql(&mut session, "SELECT @@global.save_query_result").rows,
        vec![vec![Cell::Int(1)]]
    );
    sql(
        &mut session,
        "/* cloud_nonuser */ SET GLOBAL save_query_result = OFF",
    );
    assert_eq!(
        sql(&mut session, "SELECT @@global.save_query_result").rows,
        vec![vec![Cell::Int(0)]]
    );
}

#[test]
fn global_session_defaults_and_sql_prepare_follow_mo_shapes() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut session = engine.session();
    assert_eq!(
        sql(
            &mut session,
            "SELECT @@save_query_result, @@query_result_maxsize, @@query_result_timeout"
        )
        .rows,
        vec![vec![Cell::Int(0), Cell::UInt(100), Cell::UInt(24)]]
    );
    sql(&mut session, "SET GLOBAL query_result_maxsize = 7");
    assert_eq!(
        sql(&mut session, "SELECT @@query_result_maxsize").rows,
        vec![vec![Cell::UInt(100)]]
    );
    let mut other = engine.session();
    assert_eq!(
        sql(&mut other, "SELECT @@query_result_maxsize").rows,
        vec![vec![Cell::UInt(7)]]
    );
    sql(&mut session, "SET SESSION query_result_maxsize = 3");
    sql(&mut session, "SET SESSION query_result_maxsize = DEFAULT");
    assert_eq!(
        sql(&mut session, "SELECT @@query_result_maxsize").rows,
        vec![vec![Cell::UInt(7)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SHOW GLOBAL VARIABLES LIKE 'query_result_maxsize'"
        )
        .rows,
        vec![vec![
            Cell::Text("query_result_maxsize".into()),
            Cell::UInt(7)
        ]]
    );

    sql(&mut session, "SET save_query_result = ON");
    sql(&mut session, "/* save_result */ SELECT 5 AS n");
    let id = query_id(&mut session, -1);
    sql(&mut session, &format!("SET @saved_id = '{id}'"));
    let error = session
        .execute(
            "PREPARE bad FROM 'SELECT count(*) FROM result_scan(?)'",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!(error.code, 20301);
    assert!(error.message.contains("invalid argument of result_scan"));
    assert_eq!(
        session
            .execute("EXECUTE bad USING @saved_id", &[], false)
            .unwrap_err()
            .code,
        20400
    );
    sql(
        &mut session,
        "PREPARE good FROM 'SELECT count(*) FROM meta_scan(?)'",
    );
    assert_eq!(
        sql(&mut session, "EXECUTE good USING @saved_id").rows,
        vec![vec![Cell::Int(1)]]
    );
}

#[test]
fn corrupt_sidecar_record_format_and_orphan_fail_closed() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "SET save_query_result = ON");
    sql(&mut session, "/* save_result */ SELECT 1 AS n");
    let id = query_id(&mut session, -1);
    drop(session);
    fixture.engine.take();

    let sidecar = fixture.path.join("query_results.redb");
    let db = Database::open(&sidecar).unwrap();
    let tx = db.begin_write().unwrap();
    let (key, original) = {
        let records = tx.open_table(RECORDS).unwrap();
        let (key, value) = records.iter().unwrap().next().unwrap().unwrap();
        (key.value().to_owned(), value.value().to_vec())
    };
    let mut json: serde_json::Value = serde_json::from_slice(&original).unwrap();
    json["query_id"] = serde_json::Value::String("d8fb97e7-e30e-11ed-8d80-d6aeb943c8b4".into());
    let corrupted = serde_json::to_vec(&json).unwrap();
    tx.open_table(RECORDS)
        .unwrap()
        .insert(key.as_str(), corrupted.as_slice())
        .unwrap();
    tx.commit().unwrap();
    drop(db);
    assert!(Engine::open(&fixture.path).is_err());

    let db = Database::open(&sidecar).unwrap();
    let tx = db.begin_write().unwrap();
    tx.open_table(RECORDS)
        .unwrap()
        .insert(key.as_str(), original.as_slice())
        .unwrap();
    tx.commit().unwrap();
    drop(db);
    let engine = Engine::open(&fixture.path).unwrap();
    let mut session = engine.session();
    sql(&mut session, "SET save_query_result = ON");
    assert_eq!(scan(&mut session, &id).rows, vec![vec![Cell::Int(1)]]);
    drop((session, engine));

    let db = Database::open(&sidecar).unwrap();
    let tx = db.begin_write().unwrap();
    tx.open_table(FORMAT).unwrap().insert("version", 2).unwrap();
    tx.commit().unwrap();
    drop(db);
    assert!(
        Engine::open(&fixture.path)
            .err()
            .unwrap()
            .message
            .contains("unsupported query result storage format")
    );

    let mut orphan: serde_json::Value = serde_json::from_slice(&original).unwrap();
    orphan["account_id"] = serde_json::Value::from(999);
    let orphan = serde_json::to_vec(&orphan).unwrap();
    let db = Database::open(&sidecar).unwrap();
    let tx = db.begin_write().unwrap();
    tx.open_table(FORMAT).unwrap().insert("version", 1).unwrap();
    tx.open_table(RECORDS)
        .unwrap()
        .insert(format!("{:016x}:{id}", 999).as_str(), orphan.as_slice())
        .unwrap();
    tx.open_table(SETTINGS)
        .unwrap()
        .insert(
            999,
            br#"{"enabled":true,"maxsize":100,"timeout":24}"#.as_slice(),
        )
        .unwrap();
    tx.commit().unwrap();
    drop(db);

    let engine = Engine::open(&fixture.path).unwrap();
    let mut session = engine.session();
    sql(&mut session, "SET save_query_result = ON");
    assert_eq!(scan(&mut session, &id).rows, vec![vec![Cell::Int(1)]]);
    drop((session, engine));
    let db = Database::open(&sidecar).unwrap();
    let tx = db.begin_read().unwrap();
    assert_eq!(tx.open_table(RECORDS).unwrap().iter().unwrap().count(), 1);
    assert!(tx.open_table(SETTINGS).unwrap().get(999).unwrap().is_none());
}
