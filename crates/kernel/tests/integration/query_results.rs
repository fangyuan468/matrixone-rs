use crate::common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine, Reply, Session, TransactionIsolation};

fn sidecar(path: &std::path::Path) -> rocksdb::DB {
    rocksdb::DB::open(
        &rocksdb::Options::default(),
        path.join("query_results.rocks"),
    )
    .unwrap()
}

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
fn historical_unmarked_sql_execute_saves_and_rechecks_permissions() {
    let fixture = Fixture::new();
    let engine = Engine::open_service(
        &fixture.path.join("unmarked-prepared-history"),
        TransactionIsolation::Snapshot,
        true,
    )
    .unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE TABLE hist(id INT PRIMARY KEY)",
        "INSERT INTO hist VALUES (1)",
        "CREATE SNAPSHOT saved FOR TABLE default hist",
        "CREATE ROLE history_exec_reader",
        "CREATE USER history_exec_user IDENTIFIED BY 'synthetic' DEFAULT ROLE history_exec_reader",
        "GRANT SELECT ON TABLE default.hist TO history_exec_reader",
    ] {
        sql(&mut admin, statement);
    }
    let identity = engine
        .internal_account_user("sys", "history_exec_user", None)
        .unwrap()
        .unwrap()
        .session;
    let mut reader = engine.session_for_user(identity).unwrap();
    sql(&mut reader, "SET save_query_result=ON");
    reader
        .execute(
            "/* save_result */ SELECT id FROM hist {snapshot='saved'}",
            &[],
            true,
        )
        .unwrap();
    let binary_prepare_id = query_id(&mut reader, -1);
    assert!(
        reader
            .execute(
                &format!("SELECT * FROM meta_scan('{binary_prepare_id}')"),
                &[],
                false
            )
            .unwrap_err()
            .message
            .contains("not found")
    );
    sql(
        &mut reader,
        "PREPARE p FROM \"SELECT id FROM hist {snapshot='saved'}\"",
    );
    let prepare_id = query_id(&mut reader, -1);
    assert!(
        reader
            .execute(
                &format!("SELECT * FROM meta_scan('{prepare_id}')"),
                &[],
                false
            )
            .unwrap_err()
            .message
            .contains("not found")
    );
    assert_eq!(
        sql(&mut reader, "SELECT id FROM hist {snapshot='saved'}").rows,
        vec![vec![Cell::Int(1)]]
    );
    let direct_id = query_id(&mut reader, -1);
    assert!(
        reader
            .execute(
                &format!("SELECT * FROM meta_scan('{direct_id}')"),
                &[],
                false
            )
            .unwrap_err()
            .message
            .contains("not found")
    );
    sql(&mut reader, "SET save_query_result=OFF");
    assert_eq!(sql(&mut reader, "EXECUTE p").rows, vec![vec![Cell::Int(1)]]);
    let disabled_id = query_id(&mut reader, -1);
    sql(&mut reader, "SET save_query_result=ON");
    assert!(
        reader
            .execute(
                &format!("SELECT * FROM meta_scan('{disabled_id}')"),
                &[],
                false
            )
            .unwrap_err()
            .message
            .contains("not found")
    );
    assert_eq!(sql(&mut reader, "EXECUTE p").rows, vec![vec![Cell::Int(1)]]);
    let id = query_id(&mut reader, -1);
    assert_eq!(scan(&mut reader, &id).rows, vec![vec![Cell::Int(1)]]);
    assert_eq!(
        sql(
            &mut reader,
            &format!("SELECT count(*) FROM meta_scan('{id}')")
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
    sql(
        &mut reader,
        "PREPARE empty_p FROM \"SELECT id FROM hist {snapshot='saved'} WHERE id=99\"",
    );
    assert!(sql(&mut reader, "EXECUTE empty_p").rows.is_empty());
    let empty_id = query_id(&mut reader, -1);
    assert_eq!(
        sql(
            &mut reader,
            &format!("SELECT result_path FROM meta_scan('{empty_id}')")
        )
        .rows,
        vec![vec![Cell::Text(String::new())]]
    );
    assert!(
        reader
            .execute(
                &format!("SELECT * FROM result_scan('{empty_id}')"),
                &[],
                false
            )
            .unwrap_err()
            .message
            .contains("empty query result")
    );
    sql(&mut reader, "SET save_query_result=OFF");
    for function in ["result_scan", "meta_scan"] {
        assert!(
            reader
                .execute(&format!("SELECT * FROM {function}('{id}')"), &[], false)
                .unwrap_err()
                .message
                .contains("no configure")
        );
    }
    sql(&mut reader, "SET save_query_result=ON");
    sql(
        &mut admin,
        "REVOKE SELECT ON TABLE default.hist FROM history_exec_reader",
    );
    for function in ["result_scan", "meta_scan"] {
        assert!(
            reader
                .execute(&format!("SELECT * FROM {function}('{id}')"), &[], false)
                .is_err()
        );
    }
    sql(
        &mut admin,
        "GRANT SELECT ON TABLE default.hist TO history_exec_reader",
    );
    assert_eq!(scan(&mut reader, &id).rows, vec![vec![Cell::Int(1)]]);
    assert_eq!(
        sql(
            &mut reader,
            &format!("SELECT count(*) FROM meta_scan('{id}')")
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
}

#[test]
fn unmarked_sql_execute_and_show_keep_existing_save_behavior() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "SET save_query_result=ON");
    sql(&mut session, "PREPARE p FROM 'SELECT 7 AS n'");
    assert_eq!(
        sql(&mut session, "EXECUTE p").rows,
        vec![vec![Cell::Int(7)]]
    );
    let id = query_id(&mut session, -1);
    assert_eq!(scan(&mut session, &id).rows, vec![vec![Cell::Int(7)]]);
    let shown = sql(&mut session, "SHOW VARIABLES LIKE 'save_query_result'");
    let show_id = query_id(&mut session, -1);
    assert_eq!(scan(&mut session, &show_id).rows, shown.rows);
    session
        .execute("/* save_result */ SELECT 8 AS n", &[], true)
        .unwrap();
    let prepare_id = query_id(&mut session, -1);
    assert!(
        session
            .execute(
                &format!("SELECT * FROM meta_scan('{prepare_id}')"),
                &[],
                false
            )
            .unwrap_err()
            .message
            .contains("not found")
    );
}

#[test]
fn historical_prepare_execute_rechecks_bound_database_for_both_scans() {
    let fixture = Fixture::new();
    let engine = Engine::open_service(
        &fixture.path.join("prepared-database"),
        TransactionIsolation::Snapshot,
        true,
    )
    .unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE DATABASE a",
        "CREATE DATABASE b",
        "CREATE TABLE a.hist(id INT PRIMARY KEY)",
        "CREATE TABLE a.live(id INT PRIMARY KEY)",
        "CREATE TABLE b.live(id INT PRIMARY KEY)",
        "INSERT INTO a.hist VALUES (1)",
        "INSERT INTO a.live VALUES (1)",
        "INSERT INTO b.live VALUES (1)",
        "CREATE SNAPSHOT saved FOR TABLE a hist",
        "CREATE ROLE prepared_reader",
        "CREATE USER prepared_user IDENTIFIED BY 'synthetic' DEFAULT ROLE prepared_reader",
        "GRANT CONNECT ON ACCOUNT * TO prepared_reader",
        "GRANT SELECT ON TABLE a.hist TO prepared_reader",
        "GRANT SELECT ON TABLE a.live TO prepared_reader",
        "GRANT SELECT ON TABLE b.live TO prepared_reader",
    ] {
        sql(&mut admin, statement);
    }
    let identity = engine
        .internal_account_user("sys", "prepared_user", None)
        .unwrap()
        .unwrap()
        .session;
    let mut reader = engine.session_for_user(identity).unwrap();
    sql(&mut reader, "SET save_query_result=ON");
    sql(&mut reader, "USE a");
    sql(
        &mut reader,
        "PREPARE p FROM \"/* save_result */ SELECT h.id FROM hist {snapshot='saved'} h JOIN live l ON h.id=l.id\"",
    );
    sql(&mut reader, "USE b");
    assert_eq!(sql(&mut reader, "EXECUTE p").rows, vec![vec![Cell::Int(1)]]);
    let id = query_id(&mut reader, -1);
    assert_eq!(scan(&mut reader, &id).rows, vec![vec![Cell::Int(1)]]);
    assert_eq!(
        sql(
            &mut reader,
            &format!("SELECT count(*) FROM meta_scan('{id}')")
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
    sql(
        &mut admin,
        "REVOKE SELECT ON TABLE a.live FROM prepared_reader",
    );
    for function in ["result_scan", "meta_scan"] {
        assert!(
            reader
                .execute(&format!("SELECT * FROM {function}('{id}')"), &[], false)
                .is_err(),
            "{function} must check a.live"
        );
    }
    sql(
        &mut admin,
        "GRANT SELECT ON TABLE a.live TO prepared_reader",
    );
    assert_eq!(scan(&mut reader, &id).rows, vec![vec![Cell::Int(1)]]);
    assert_eq!(
        sql(
            &mut reader,
            &format!("SELECT count(*) FROM meta_scan('{id}')")
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
}

#[test]
fn historical_cte_prevalidation_captures_role_rewritten_sources() {
    let fixture = Fixture::new();
    let engine = Engine::open_service(
        &fixture.path.join("rewritten-cte"),
        TransactionIsolation::Snapshot,
        true,
    )
    .unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE TABLE hist(id INT PRIMARY KEY)",
        "CREATE TABLE live_a(id INT PRIMARY KEY)",
        "CREATE TABLE live_b(id INT PRIMARY KEY)",
        "INSERT INTO hist VALUES (1)",
        "INSERT INTO live_a VALUES (1)",
        "INSERT INTO live_b VALUES (1)",
        "CREATE SNAPSHOT saved FOR TABLE default hist",
        "CREATE ROLE cte_remap_reader",
        "ALTER ROLE cte_remap_reader ADD RULE \"SELECT id FROM default.live_b\" ON TABLE default.live_a",
        "CREATE USER cte_remap_user IDENTIFIED BY 'synthetic' DEFAULT ROLE cte_remap_reader",
        "GRANT SELECT ON TABLE default.hist TO cte_remap_reader",
        "GRANT SELECT ON TABLE default.live_a TO cte_remap_reader",
        "GRANT SELECT ON TABLE default.live_b TO cte_remap_reader",
    ] {
        sql(&mut admin, statement);
    }
    let identity = engine
        .internal_account_user("sys", "cte_remap_user", None)
        .unwrap()
        .unwrap()
        .session;
    let mut reader = engine.session_for_user(identity).unwrap();
    sql(&mut reader, "SET enable_remap_hint=1");
    sql(&mut reader, "SET save_query_result=ON");
    assert_eq!(sql(&mut reader, "WITH unused AS (SELECT id FROM live_a) /* save_result */ SELECT id FROM hist {snapshot='saved'}").rows, vec![vec![Cell::Int(1)]]);
    let id = query_id(&mut reader, -1);
    assert_eq!(scan(&mut reader, &id).rows, vec![vec![Cell::Int(1)]]);
    assert_eq!(
        sql(
            &mut reader,
            &format!("SELECT count(*) FROM meta_scan('{id}')")
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
    sql(
        &mut admin,
        "REVOKE SELECT ON TABLE default.live_b FROM cte_remap_reader",
    );
    for function in ["result_scan", "meta_scan"] {
        assert!(
            reader
                .execute(&format!("SELECT * FROM {function}('{id}')"), &[], false)
                .is_err(),
            "{function} must check rewritten live_b"
        );
    }
    sql(
        &mut admin,
        "GRANT SELECT ON TABLE default.live_b TO cte_remap_reader",
    );
    assert_eq!(scan(&mut reader, &id).rows, vec![vec![Cell::Int(1)]]);
    assert_eq!(
        sql(
            &mut reader,
            &format!("SELECT count(*) FROM meta_scan('{id}')")
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
}

#[test]
fn historical_prepare_execute_empty_select_has_no_result_path() {
    let fixture = Fixture::new();
    let engine = Engine::open_service(
        &fixture.path.join("prepared-empty"),
        TransactionIsolation::Snapshot,
        true,
    )
    .unwrap();
    let mut session = engine.session();
    for statement in [
        "CREATE TABLE hist(id INT PRIMARY KEY)",
        "INSERT INTO hist VALUES (1)",
        "CREATE SNAPSHOT saved FOR TABLE default hist",
        "SET save_query_result=ON",
        "PREPARE p FROM \"/* save_result */ SELECT id FROM hist {snapshot='saved'} WHERE id=99\"",
    ] {
        sql(&mut session, statement);
    }
    assert!(sql(&mut session, "EXECUTE p").rows.is_empty());
    let id = query_id(&mut session, -1);
    assert_eq!(
        sql(
            &mut session,
            &format!("SELECT result_path, savedRowCount, queryRowCount FROM meta_scan('{id}')")
        )
        .rows,
        vec![vec![
            Cell::Text(String::new()),
            Cell::UInt(0),
            Cell::UInt(0)
        ]]
    );
    let error = session
        .execute(&format!("SELECT * FROM result_scan('{id}')"), &[], false)
        .unwrap_err();
    assert!(error.message.contains("empty query result"));
}

#[test]
fn historical_saved_results_keep_bound_identities_and_recheck_live_grants() {
    let fixture = Fixture::new();
    let path = fixture.path.join("historical-results");
    let saved;
    {
        let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, true).unwrap();
        let mut admin = engine.session();
        for statement in [
            "CREATE TABLE items(id INT PRIMARY KEY, n INT)",
            "INSERT INTO items VALUES (1, 10)",
            "CREATE SNAPSHOT first FOR TABLE default items",
            "UPDATE items SET n = 20 WHERE id = 1",
            "CREATE SNAPSHOT second FOR TABLE default items",
            "UPDATE items SET n = 30 WHERE id = 1",
            "CREATE ROLE history_reader",
            "CREATE USER history_user IDENTIFIED BY 'synthetic' DEFAULT ROLE history_reader",
            "GRANT SELECT ON TABLE default.items TO history_reader",
        ] {
            sql(&mut admin, statement);
        }
        let identity = engine
            .internal_account_user("sys", "history_user", None)
            .unwrap()
            .unwrap()
            .session;
        let mut reader = engine.session_for_user(identity).unwrap();
        sql(&mut reader, "SET save_query_result = ON");
        let statement = "/* save_result */ SELECT a.n, b.n, c.n FROM items {snapshot='first'} a JOIN items {snapshot='second'} b ON a.id=b.id JOIN items c ON b.id=c.id";
        sql(
            &mut admin,
            "REVOKE SELECT ON TABLE default.items FROM history_reader",
        );
        assert!(reader.execute(statement, &[], false).is_err());
        sql(
            &mut admin,
            "GRANT SELECT ON TABLE default.items TO history_reader",
        );
        let result = sql(&mut reader, statement);
        assert_eq!(
            result.rows,
            vec![vec![Cell::Int(10), Cell::Int(20), Cell::Int(30)]]
        );
        saved = query_id(&mut reader, -1);
        sql(
            &mut admin,
            "CREATE ACCOUNT other ADMIN_NAME admin IDENTIFIED BY 'synthetic'",
        );
        let tenant = engine
            .internal_account_admin("other", "admin")
            .unwrap()
            .unwrap()
            .tenant;
        let mut other = engine.session_for_tenant(tenant).unwrap();
        sql(&mut other, "SET save_query_result = ON");
        assert!(
            other
                .execute(&format!("SELECT * FROM result_scan('{saved}')"), &[], false)
                .is_err()
        );
        sql(&mut admin, "DROP SNAPSHOT first");
        sql(&mut admin, "DROP SNAPSHOT second");
        assert_eq!(scan(&mut reader, &saved).rows, result.rows);
        sql(&mut admin, "CREATE SNAPSHOT first FOR TABLE default items");
        assert_eq!(scan(&mut reader, &saved).rows, result.rows);
        sql(&mut admin, "DROP SNAPSHOT first");
        assert_eq!(
            sql(
                &mut reader,
                &format!("SELECT count(*) FROM meta_scan('{saved}')")
            )
            .rows,
            vec![vec![Cell::Int(1)]]
        );
        sql(
            &mut admin,
            "REVOKE SELECT ON TABLE default.items FROM history_reader",
        );
        assert!(
            reader
                .execute(&format!("SELECT * FROM result_scan('{saved}')"), &[], false)
                .is_err()
        );
        assert!(
            reader
                .execute(&format!("SELECT * FROM meta_scan('{saved}')"), &[], false)
                .is_err()
        );
        sql(
            &mut admin,
            "GRANT SELECT ON TABLE default.items TO history_reader",
        );
        assert_eq!(scan(&mut reader, &saved).rows, result.rows);
        sql(&mut admin, "DROP TABLE items");
        sql(&mut admin, "CREATE TABLE items(id INT PRIMARY KEY, n INT)");
        sql(
            &mut admin,
            "GRANT SELECT ON TABLE default.items TO history_reader",
        );
        sql(&mut admin, "CREATE SNAPSHOT first FOR TABLE default items");
        assert!(
            reader
                .execute(&format!("SELECT * FROM result_scan('{saved}')"), &[], false)
                .is_err()
        );
    }
    {
        let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
        let mut admin = engine.session();
        sql(&mut admin, "SET save_query_result = ON");
        assert_eq!(
            scan(&mut admin, &saved).rows,
            vec![vec![Cell::Int(10), Cell::Int(20), Cell::Int(30)]]
        );
    }
}

#[test]
fn historical_result_state_does_not_leak_after_failure_or_new_statement() {
    let fixture = Fixture::new();
    let engine = Engine::open_service(
        &fixture.path.join("state"),
        TransactionIsolation::Snapshot,
        true,
    )
    .unwrap();
    let mut session = engine.session();
    for statement in [
        "CREATE TABLE items(id INT PRIMARY KEY)",
        "INSERT INTO items VALUES (1)",
        "CREATE SNAPSHOT first FOR TABLE default items",
        "SET save_query_result = ON",
    ] {
        sql(&mut session, statement);
    }
    assert!(
        session
            .execute(
                "/* save_result */ SELECT missing FROM items {snapshot='first'}",
                &[],
                false
            )
            .is_err()
    );
    sql(&mut session, "/* save_result */ SELECT 42 AS n");
    let id = query_id(&mut session, -1);
    assert_eq!(scan(&mut session, &id).rows, vec![vec![Cell::Int(42)]]);
    sql(&mut session, "BEGIN");
    sql(
        &mut session,
        "/* save_result */ SELECT id FROM items {snapshot='first'}",
    );
    let id = query_id(&mut session, -1);
    sql(&mut session, "ROLLBACK");
    sql(&mut session, "DROP SNAPSHOT first");
    assert_eq!(scan(&mut session, &id).rows, vec![vec![Cell::Int(1)]]);
    sql(
        &mut session,
        "CREATE SNAPSHOT second FOR TABLE default items",
    );
    sql(
        &mut session,
        "/* save_result */ SELECT id FROM items {snapshot='second'} WHERE id = 99",
    );
    let empty = query_id(&mut session, -1);
    assert!(
        session
            .execute(&format!("SELECT * FROM result_scan('{empty}')"), &[], false)
            .is_err()
    );
    sql(&mut session, "SET query_result_timeout = 0");
    sql(
        &mut session,
        "/* save_result */ SELECT id FROM items {snapshot='second'}",
    );
    let expired = query_id(&mut session, -1);
    assert!(
        session
            .execute(
                &format!("SELECT * FROM result_scan('{expired}')"),
                &[],
                false
            )
            .is_err()
    );
    sql(&mut session, "SET save_query_result = OFF");
    sql(
        &mut session,
        "/* save_result */ SELECT id FROM items {snapshot='second'}",
    );
    let disabled = query_id(&mut session, -1);
    sql(&mut session, "SET save_query_result = ON");
    assert!(
        session
            .execute(
                &format!("SELECT * FROM result_scan('{disabled}')"),
                &[],
                false
            )
            .is_err()
    );
}

#[test]
fn historical_sources_corruption_fails_closed_and_old_records_still_open() {
    let fixture = Fixture::new();
    let path = fixture.path.join("corruption");
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, true).unwrap();
    let mut session = engine.session();
    for statement in [
        "CREATE TABLE items(id INT PRIMARY KEY)",
        "INSERT INTO items VALUES (1)",
        "CREATE SNAPSHOT first FOR TABLE default items",
        "SET save_query_result = ON",
        "/* save_result */ SELECT id FROM items {snapshot='first'}",
    ] {
        sql(&mut session, statement);
    }
    let id = query_id(&mut session, -1);
    drop((session, engine));
    let key = format!("{:016x}:{id}", 0);
    let physical_key = crate::common::physical::key("query_result_records_v1", key.as_bytes());
    let original = sidecar(&path).get(&physical_key).unwrap().unwrap();
    let mut record: serde_json::Value = serde_json::from_slice(&original).unwrap();
    for damage in [
        serde_json::Value::Null,
        serde_json::json!({}),
        serde_json::json!({"historical": [], "ordinary": []}),
        serde_json::json!({"historical": [{"tenant": 0, "relation": "default.items", "database_id": 0, "table_id": 1, "snapshot_id": 1}], "ordinary": []}),
    ] {
        record["historical_sources"] = damage;
        sidecar(&path)
            .put(&physical_key, serde_json::to_vec(&record).unwrap())
            .unwrap();
        assert!(Engine::open_service(&path, TransactionIsolation::Snapshot, false).is_err());
    }
    sidecar(&path).put(&physical_key, original).unwrap();
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    let mut session = engine.session();
    sql(&mut session, "SET save_query_result = ON");
    assert_eq!(scan(&mut session, &id).rows, vec![vec![Cell::Int(1)]]);
}

#[test]
fn historical_cte_checks_and_saved_result_dependencies_recheck_permissions() {
    let fixture = Fixture::new();
    let engine = Engine::open_service(
        &fixture.path.join("cte"),
        TransactionIsolation::Snapshot,
        true,
    )
    .unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE TABLE hist(id INT PRIMARY KEY)",
        "CREATE TABLE live(id INT PRIMARY KEY)",
        "INSERT INTO hist VALUES (1)",
        "INSERT INTO live VALUES (1)",
        "CREATE SNAPSHOT first FOR TABLE default hist",
        "CREATE ROLE history_cte_reader",
        "CREATE USER history_cte_user IDENTIFIED BY 'synthetic' DEFAULT ROLE history_cte_reader",
        "GRANT SELECT ON TABLE default.hist TO history_cte_reader",
        "GRANT SELECT ON TABLE default.live TO history_cte_reader",
    ] {
        sql(&mut admin, statement);
    }
    let identity = engine
        .internal_account_user("sys", "history_cte_user", None)
        .unwrap()
        .unwrap()
        .session;
    let mut reader = engine.session_for_user(identity).unwrap();
    sql(&mut reader, "SET save_query_result = ON");
    sql(
        &mut reader,
        "WITH h AS (SELECT id FROM hist {snapshot='first'}), l AS (SELECT id FROM live) /* save_result */ SELECT h.id FROM h JOIN l ON h.id=l.id",
    );
    let first = query_id(&mut reader, -1);
    sql(
        &mut reader,
        &format!("/* save_result */ SELECT id FROM result_scan('{first}') AS r"),
    );
    let nested = query_id(&mut reader, -1);
    sql(&mut admin, "DROP SNAPSHOT first");
    assert_eq!(scan(&mut reader, &nested).rows, vec![vec![Cell::Int(1)]]);
    sql(
        &mut admin,
        "REVOKE SELECT ON TABLE default.live FROM history_cte_reader",
    );
    assert!(
        reader
            .execute(&format!("SELECT * FROM result_scan('{first}')"), &[], false)
            .is_err()
    );
    assert!(
        reader
            .execute(
                &format!("SELECT * FROM result_scan('{nested}')"),
                &[],
                false
            )
            .is_err()
    );
}

#[test]
fn historical_results_with_persistent_view_are_rejected() {
    let fixture = Fixture::new();
    let engine = Engine::open_service(
        &fixture.path.join("view"),
        TransactionIsolation::Snapshot,
        true,
    )
    .unwrap();
    let mut session = engine.session();
    for statement in [
        "CREATE TABLE hist(id INT PRIMARY KEY)",
        "CREATE TABLE live(id INT PRIMARY KEY)",
        "INSERT INTO hist VALUES (1)",
        "INSERT INTO live VALUES (1)",
        "CREATE SNAPSHOT first FOR TABLE default hist",
        "CREATE VIEW v AS SELECT id FROM live",
        "SET save_query_result = ON",
    ] {
        sql(&mut session, statement);
    }
    let error = session.execute("WITH h AS (SELECT id FROM hist {snapshot='first'}), x AS (SELECT id FROM v) /* save_result */ SELECT h.id FROM h JOIN x ON h.id=x.id", &[], false).unwrap_err();
    assert_eq!(error.code, 1235);
    assert!(error.message.contains("view or temporary"));
}

#[test]
fn legacy_historical_queries_remain_readable_but_cannot_be_saved() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE items(id INT PRIMARY KEY)",
        "INSERT INTO items VALUES (1)",
        "CREATE SNAPSHOT first FOR TABLE default items",
        "SET save_query_result = ON",
    ] {
        sql(&mut session, statement);
    }
    assert_eq!(
        sql(&mut session, "SELECT id FROM items {snapshot='first'}").rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        session
            .execute(
                "/* save_result */ SELECT id FROM items {snapshot='first'}",
                &[],
                false,
            )
            .unwrap()
            .rows,
        vec![vec![Cell::Int(1)]]
    );
    let id = query_id(&mut session, -1);
    sql(&mut session, "INSERT INTO items VALUES (2)");
    assert_eq!(
        sql(
            &mut session,
            &format!("SELECT * FROM result_scan('{id}') ORDER BY id")
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT id FROM items {snapshot='first'}").rows,
        vec![vec![Cell::Int(1)]]
    );
}

#[test]
fn service_column_query_result_scan_survives_reopen() {
    let fixture = Fixture::new();
    let path = fixture.path.join("column-service");
    let saved_id;
    {
        let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, true).unwrap();
        let mut session = engine.session();
        for statement in [
            "CREATE TABLE sales(id INT PRIMARY KEY, region VARCHAR(20), amount INT)",
            "CREATE TABLE regions(id INT PRIMARY KEY, label VARCHAR(20))",
            "INSERT INTO sales VALUES (1, 'east', 10), (2, 'west', 20)",
            "INSERT INTO regions VALUES (1, 'A'), (2, 'B')",
            "SET save_query_result = ON",
        ] {
            sql(&mut session, statement);
        }
        let expected = sql(
            &mut session,
            "/* save_result */ SELECT s.id, r.label, s.amount FROM sales s JOIN regions r ON s.id = r.id ORDER BY s.id",
        );
        assert_eq!(
            expected.rows,
            vec![
                vec![Cell::Int(1), Cell::Text("A".into()), Cell::Int(10)],
                vec![Cell::Int(2), Cell::Text("B".into()), Cell::Int(20)],
            ]
        );
        assert_eq!(
            sql(&mut session, "SELECT * FROM result_scan(last_query_id())").rows,
            expected.rows
        );
        saved_id = query_id(&mut session, -2);
        sql(&mut session, "UPDATE sales SET amount = 99 WHERE id = 1");
        assert_eq!(scan(&mut session, &saved_id).rows, expected.rows);
        assert_eq!(
            sql(
                &mut session,
                &format!(
                    "SELECT saved.id, saved.amount, sales.amount FROM result_scan('{saved_id}') saved JOIN sales ON saved.id = sales.id ORDER BY saved.id"
                )
            )
            .rows,
            vec![
                vec![Cell::Int(1), Cell::Int(10), Cell::Int(99)],
                vec![Cell::Int(2), Cell::Int(20), Cell::Int(20)],
            ]
        );
    }
    {
        let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
        let mut session = engine.session();
        sql(&mut session, "SET save_query_result = ON");
        assert_eq!(
            scan(&mut session, &saved_id).rows,
            vec![
                vec![Cell::Int(1), Cell::Text("A".into()), Cell::Int(10)],
                vec![Cell::Int(2), Cell::Text("B".into()), Cell::Int(20)],
            ]
        );
    }
}

#[test]
fn service_column_saved_result_rechecks_revoked_privilege_and_empty_result() {
    let fixture = Fixture::new();
    let engine = Engine::open_service(
        &fixture.path.join("column-result-auth"),
        TransactionIsolation::Snapshot,
        true,
    )
    .unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE TABLE items(id INT PRIMARY KEY)",
        "INSERT INTO items VALUES (1)",
        "CREATE ROLE result_reader",
        "CREATE USER result_user IDENTIFIED BY 'synthetic' DEFAULT ROLE result_reader",
        "GRANT SELECT ON TABLE default.items TO result_reader",
    ] {
        sql(&mut admin, statement);
    }
    let identity = engine
        .internal_account_user("sys", "result_user", None)
        .unwrap()
        .unwrap()
        .session;
    let mut reader = engine.session_for_user(identity).unwrap();
    sql(&mut reader, "SET save_query_result = ON");
    let empty = sql(
        &mut reader,
        "/* save_result */ SELECT id FROM items WHERE id = 99",
    );
    assert!(empty.rows.is_empty());
    let empty_id = query_id(&mut reader, -1);
    assert!(
        reader
            .execute(
                &format!("SELECT * FROM result_scan('{empty_id}')"),
                &[],
                false
            )
            .is_err()
    );
    sql(&mut reader, "/* save_result */ SELECT id FROM items");
    let saved = query_id(&mut reader, -1);
    assert_eq!(scan(&mut reader, &saved).rows, vec![vec![Cell::Int(1)]]);
    sql(
        &mut admin,
        "REVOKE SELECT ON TABLE default.items FROM result_reader",
    );
    assert!(
        reader
            .execute(&format!("SELECT * FROM result_scan('{saved}')"), &[], false)
            .is_err()
    );
}

#[test]
fn empty_select_keeps_metadata_but_has_no_result_path() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE numbers(n INT)");
    sql(&mut session, "SET save_query_result = ON");
    let empty = sql(&mut session, "/* save_result */ SELECT n FROM numbers");
    assert!(empty.rows.is_empty());
    let id = query_id(&mut session, -1);
    assert_eq!(
        sql(
            &mut session,
            &format!("SELECT result_path, savedRowCount, queryRowCount FROM meta_scan('{id}')")
        )
        .rows,
        vec![vec![
            Cell::Text(String::new()),
            Cell::UInt(0),
            Cell::UInt(0)
        ]]
    );
    for prepare in [false, true] {
        assert_eq!(
            session
                .execute(&format!("SELECT * FROM result_scan('{id}')"), &[], prepare)
                .unwrap_err()
                .message,
            "invalid input: empty query result"
        );
    }
    sql(
        &mut session,
        "/* save_result */ SELECT count(*) AS total FROM numbers",
    );
    let aggregate = query_id(&mut session, -1);
    assert_eq!(
        scan(&mut session, &aggregate).rows,
        vec![vec![Cell::Int(0)]]
    );
    assert!(
        session
            .execute("/* save_result */ SELECT missing FROM numbers", &[], false)
            .is_err()
    );
    let failed = query_id(&mut session, -1);
    assert!(
        session
            .execute(
                &format!("SELECT * FROM result_scan('{failed}')"),
                &[],
                false
            )
            .unwrap_err()
            .message
            .contains("not found")
    );
}

#[test]
fn cte_marker_saves_result_and_rechecks_underlying_permissions() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE TABLE allowed(n INT)",
        "CREATE TABLE other(n INT)",
        "INSERT INTO allowed VALUES (7)",
        "INSERT INTO other VALUES (7)",
        "CREATE ROLE cte_reader",
        "CREATE USER cte_user IDENTIFIED BY 'synthetic' DEFAULT ROLE cte_reader",
        "GRANT SELECT ON TABLE default.allowed TO cte_reader",
        "GRANT SELECT ON TABLE default.other TO cte_reader",
    ] {
        sql(&mut admin, statement);
    }
    let identity = engine
        .internal_account_user("sys", "cte_user", None)
        .unwrap()
        .unwrap()
        .session;
    let mut reader = engine.session_for_user(identity).unwrap();
    sql(&mut reader, "SET save_query_result = ON");
    for statement in [
        "WITH x AS (SELECT n FROM allowed) SELECT n FROM x",
        "/* other */ WITH x AS (SELECT n FROM allowed) /* save_result */ SELECT n FROM x",
    ] {
        sql(&mut reader, statement);
        let unsaved = query_id(&mut reader, -1);
        assert!(
            reader
                .execute(
                    &format!("SELECT * FROM result_scan('{unsaved}')"),
                    &[],
                    false
                )
                .unwrap_err()
                .message
                .contains("not found")
        );
    }
    assert_eq!(sql(&mut reader, "WITH x AS (SELECT n FROM allowed), y AS (SELECT n FROM other) /* save_result */ SELECT x.n FROM x JOIN y ON x.n=y.n").rows, vec![vec![Cell::Int(7)]]);
    let id = query_id(&mut reader, -1);
    assert_eq!(scan(&mut reader, &id).rows, vec![vec![Cell::Int(7)]]);
    assert_eq!(
        sql(
            &mut reader,
            &format!("SELECT tables FROM meta_scan('{id}')")
        )
        .rows,
        vec![vec![Cell::Text("allowed, other".into())]]
    );
    sql(
        &mut reader,
        &format!("/* save_result */ SELECT n FROM result_scan('{id}') AS r"),
    );
    let nested = query_id(&mut reader, -1);
    for table in ["allowed", "other"] {
        sql(
            &mut admin,
            &format!("REVOKE SELECT ON TABLE default.{table} FROM cte_reader"),
        );
        for saved in [&id, &nested] {
            for prepare in [false, true] {
                assert!(
                    reader
                        .execute(
                            &format!("SELECT * FROM result_scan('{saved}')"),
                            &[],
                            prepare
                        )
                        .is_err()
                );
            }
        }
        sql(
            &mut admin,
            &format!("GRANT SELECT ON TABLE default.{table} TO cte_reader"),
        );
    }
    assert_eq!(scan(&mut reader, &nested).rows, vec![vec![Cell::Int(7)]]);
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
    sql(
        &mut account,
        "WITH x AS (SELECT 43 AS answer) /* save_result */ SELECT answer FROM x",
    );
    let cte_id = query_id(&mut account, -1);
    sql(&mut system, "SET save_query_result = ON");
    for saved in [&id, &cte_id] {
        assert!(
            system
                .execute(&format!("SELECT * FROM result_scan('{saved}')"), &[], false)
                .unwrap_err()
                .message
                .contains("not found")
        );
    }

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
    assert_eq!(scan(&mut account, &cte_id).rows, vec![vec![Cell::Int(43)]]);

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
    assert!(
        crate::common::physical::keys_in(&sidecar(&fixture.path), "query_result_records_v1")
            .is_empty()
    );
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

    let (key, original) = {
        let db = sidecar(&fixture.path);
        let keys = crate::common::physical::keys_in(&db, "query_result_records_v1");
        assert_eq!(keys.len(), 1);
        let key = keys.into_iter().next().unwrap();
        let value = db
            .get(crate::common::physical::key(
                "query_result_records_v1",
                key.as_bytes(),
            ))
            .unwrap()
            .unwrap();
        (key, value)
    };
    let mut json: serde_json::Value = serde_json::from_slice(&original).unwrap();
    json["query_id"] = serde_json::Value::String("d8fb97e7-e30e-11ed-8d80-d6aeb943c8b4".into());
    let corrupted = serde_json::to_vec(&json).unwrap();
    sidecar(&fixture.path)
        .put(
            crate::common::physical::key("query_result_records_v1", key.as_bytes()),
            &corrupted,
        )
        .unwrap();
    assert!(Engine::open(&fixture.path).is_err());

    sidecar(&fixture.path)
        .put(
            crate::common::physical::key("query_result_records_v1", key.as_bytes()),
            &original,
        )
        .unwrap();
    let engine = Engine::open(&fixture.path).unwrap();
    let mut session = engine.session();
    sql(&mut session, "SET save_query_result = ON");
    assert_eq!(scan(&mut session, &id).rows, vec![vec![Cell::Int(1)]]);
    drop((session, engine));

    sidecar(&fixture.path)
        .put(
            crate::common::physical::key("query_result_format", b"version"),
            2u64.to_le_bytes(),
        )
        .unwrap();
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
    {
        let db = sidecar(&fixture.path);
        let mut batch = rocksdb::WriteBatch::default();
        batch.put(
            crate::common::physical::key("query_result_format", b"version"),
            1u64.to_le_bytes(),
        );
        batch.put(
            crate::common::physical::key(
                "query_result_records_v1",
                format!("{:016x}:{id}", 999).as_bytes(),
            ),
            &orphan,
        );
        batch.put(
            crate::common::physical::key("query_result_settings_v1", &999u64.to_le_bytes()),
            br#"{"enabled":true,"maxsize":100,"timeout":24}"#,
        );
        db.write(batch).unwrap();
    }

    let engine = Engine::open(&fixture.path).unwrap();
    let mut session = engine.session();
    sql(&mut session, "SET save_query_result = ON");
    assert_eq!(scan(&mut session, &id).rows, vec![vec![Cell::Int(1)]]);
    drop((session, engine));
    {
        let db = sidecar(&fixture.path);
        assert_eq!(
            crate::common::physical::keys_in(&db, "query_result_records_v1").len(),
            1
        );
        assert!(
            db.get(crate::common::physical::key(
                "query_result_settings_v1",
                &999u64.to_le_bytes()
            ))
            .unwrap()
            .is_none()
        );
    }
}
