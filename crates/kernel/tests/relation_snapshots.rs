mod common;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine, Session, TransactionIsolation};
use std::sync::Arc;

fn count(session: &mut mors_kernel::engine::Session, statement: &str) -> i64 {
    let reply = sql(session, statement);
    assert_eq!(reply.rows.len(), 1, "{statement}");
    assert_eq!(reply.rows[0].len(), 1, "{statement}");
    match reply.rows[0][0] {
        Cell::Int(value) => value,
        ref other => panic!("unexpected count for {statement}: {other:?}"),
    }
}

fn create_account(sys: &mut Session, name: &str) {
    sql(
        sys,
        &format!("CREATE ACCOUNT {name} ADMIN_NAME admin IDENTIFIED BY 'synthetic'"),
    );
}

fn admin(engine: &Arc<Engine>, account: &str) -> Session {
    let tenant = engine
        .internal_account_admin(account, "admin")
        .unwrap()
        .unwrap()
        .tenant;
    engine.session_for_tenant(tenant).unwrap()
}

#[test]
fn database_snapshot_create_show_drop_rollback_and_reopen() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE DATABASE example");
    sql(&mut session, "CREATE TABLE example.t(id INT PRIMARY KEY)");
    sql(&mut session, "INSERT INTO example.t VALUES (1)");
    sql(&mut session, "BEGIN");
    sql(
        &mut session,
        "CREATE SNAPSHOT discarded FOR DATABASE example",
    );
    sql(&mut session, "ROLLBACK");
    assert!(sql(&mut session, "SHOW SNAPSHOTS").rows.is_empty());
    sql(&mut session, "CREATE SNAPSHOT saved FOR DATABASE example");
    let shown = sql(&mut session, "SHOW SNAPSHOTS");
    assert_eq!(shown.rows.len(), 1);
    assert_eq!(shown.rows[0][0], Cell::Text("saved".into()));
    assert_eq!(shown.rows[0][2], Cell::Text("database".into()));
    sql(&mut session, "BEGIN");
    sql(&mut session, "DROP SNAPSHOT saved");
    sql(&mut session, "ROLLBACK");
    assert_eq!(sql(&mut session, "SHOW SNAPSHOTS").rows.len(), 1);
    drop(session);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    assert_eq!(sql(&mut session, "SHOW SNAPSHOTS").rows.len(), 1);
    sql(&mut session, "DROP SNAPSHOT saved");
    assert!(sql(&mut session, "SHOW SNAPSHOTS").rows.is_empty());
}

#[test]
fn legacy_snapshot_and_v2_database_coexist_after_reopen() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE DATABASE example");
    sql(&mut session, "CREATE TABLE example.t(id INT PRIMARY KEY)");
    sql(&mut session, "INSERT INTO example.t VALUES (1)");
    sql(&mut session, "CREATE SNAPSHOT old FOR TABLE example t");
    sql(&mut session, "CREATE SNAPSHOT newer FOR DATABASE example");
    sql(&mut session, "INSERT INTO example.t VALUES (2)");
    drop(session);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    assert_eq!(
        count(
            &mut session,
            "SELECT count(*) FROM example.t {snapshot='old'}"
        ),
        1
    );
    sql(&mut session, "DROP SNAPSHOT newer");
    assert_eq!(
        count(
            &mut session,
            "SELECT count(*) FROM example.t {snapshot='old'}"
        ),
        1
    );
}

#[test]
fn row_only_v2_snapshot_preserves_service_layout_on_reopen() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE source(id INT PRIMARY KEY)");
    sql(&mut session, "INSERT INTO source VALUES (1)");
    sql(&mut session, "CREATE SNAPSHOT saved FOR DATABASE default");
    sql(&mut session, "INSERT INTO source VALUES (2)");
    drop(session);
    fixture.engine.take();
    fixture.engine = Some(
        Engine::open_service(&fixture.path, TransactionIsolation::ReadCommitted, false).unwrap(),
    );
    let mut session = fixture.session();
    assert_eq!(
        count(
            &mut session,
            "SELECT count(*) FROM source {snapshot='saved'}"
        ),
        1
    );
    sql(&mut session, "CREATE TABLE next_table (id INT PRIMARY KEY)");
    sql(&mut session, "INSERT INTO next_table VALUES (7)");
    sql(&mut session, "CREATE TABLE clone_table CLONE next_table");
    sql(
        &mut session,
        "CREATE TABLE copy_table AS SELECT id FROM next_table",
    );
    assert_eq!(count(&mut session, "SELECT count(*) FROM clone_table"), 1);
    assert_eq!(count(&mut session, "SELECT count(*) FROM copy_table"), 1);
}

#[test]
fn account_cluster_restore_drop_and_reopen_preserve_independent_rows() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE DATABASE tpch");
    sql(&mut session, "USE tpch");
    sql(
        &mut session,
        "CREATE TABLE customer(id INT PRIMARY KEY AUTO_INCREMENT, value VARCHAR(20), UNIQUE KEY u(value))",
    );
    sql(
        &mut session,
        "CREATE TABLE lineitem(id INT PRIMARY KEY, quantity INT)",
    );
    sql(
        &mut session,
        "INSERT INTO customer VALUES(1,'saved'),(NULL,'rows')",
    );
    sql(&mut session, "INSERT INTO lineitem VALUES(1,7),(2,9)");
    sql(
        &mut session,
        "CREATE SNAPSHOT tpch_snapshot FOR ACCOUNT sys",
    );
    sql(&mut session, "CREATE SNAPSHOT tpch_cluster FOR CLUSTER");
    sql(
        &mut session,
        "CREATE SNAPSHOT IF NOT EXISTS tpch_snapshot FOR ACCOUNT sys",
    );
    sql(&mut session, "INSERT INTO customer VALUES(NULL,'later')");
    sql(&mut session, "DROP TABLE lineitem");
    sql(&mut session, "DROP TABLE customer");
    assert_eq!(
        count(
            &mut session,
            "SELECT count(*) FROM customer {snapshot='tpch_snapshot'}"
        ),
        2
    );
    assert_eq!(
        count(
            &mut session,
            "SELECT count(*) FROM tpch.lineitem {snapshot='tpch_cluster'}"
        ),
        2
    );

    sql(
        &mut session,
        "RESTORE DATABASE sys.tpch{snapshot=\"tpch_snapshot\"}",
    );
    assert_eq!(count(&mut session, "SELECT count(*) FROM customer"), 2);
    assert_eq!(count(&mut session, "SELECT count(*) FROM lineitem"), 2);
    sql(&mut session, "INSERT INTO customer VALUES(NULL,'restored')");
    sql(&mut session, "DELETE FROM lineitem WHERE id=1");
    assert_eq!(count(&mut session, "SELECT count(*) FROM customer"), 3);
    assert_eq!(
        count(
            &mut session,
            "SELECT count(*) FROM customer {snapshot='tpch_snapshot'}"
        ),
        2
    );
    assert_eq!(
        count(
            &mut session,
            "SELECT count(*) FROM lineitem {snapshot='tpch_cluster'}"
        ),
        2
    );

    sql(&mut session, "DROP DATABASE tpch");
    assert_eq!(
        count(
            &mut session,
            "SELECT count(*) FROM tpch.customer {snapshot='tpch_snapshot'}"
        ),
        2
    );
    sql(
        &mut session,
        "RESTORE DATABASE sys.tpch{snapshot=\"tpch_cluster\"}",
    );
    assert_eq!(count(&mut session, "SELECT count(*) FROM tpch.customer"), 2);
    assert_eq!(count(&mut session, "SELECT count(*) FROM tpch.lineitem"), 2);
    for reply in [sql(&mut session, "SHOW DATABASES")] {
        for row in reply.rows {
            for cell in row {
                if let Cell::Text(name) = cell {
                    assert!(!name.starts_with("__mors_s"), "{name}");
                }
            }
        }
    }

    drop(session);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    assert_eq!(
        count(
            &mut session,
            "SELECT count(*) FROM tpch.customer {snapshot='tpch_snapshot'}"
        ),
        2
    );
    assert_eq!(
        count(
            &mut session,
            "SELECT count(*) FROM tpch.lineitem {snapshot='tpch_cluster'}"
        ),
        2
    );
    sql(&mut session, "DROP SNAPSHOT tpch_snapshot");
    assert_eq!(
        session
            .execute(
                "SELECT count(*) FROM tpch.customer {snapshot='tpch_snapshot'}",
                &[],
                false,
            )
            .unwrap_err()
            .code,
        20101
    );
    assert_eq!(
        count(
            &mut session,
            "SELECT count(*) FROM tpch.customer {snapshot='tpch_cluster'}"
        ),
        2
    );
    sql(&mut session, "DROP SNAPSHOT tpch_cluster");
    sql(&mut session, "DROP SNAPSHOT IF EXISTS tpch_cluster");
    drop(session);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
}

#[test]
fn cluster_snapshot_internal_databases_stay_outside_account_catalogs_after_reopen() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE DATABASE app");
    sql(
        &mut session,
        "CREATE TABLE app.t(id INT PRIMARY KEY, value INT)",
    );
    sql(&mut session, "INSERT INTO app.t VALUES(1,10)");
    sql(&mut session, "CREATE SNAPSHOT cluster_copy FOR CLUSTER");

    assert_eq!(
        count(
            &mut session,
            "SELECT count(*) FROM mo_catalog.mo_database WHERE datname='app'"
        ),
        1
    );
    for (statement, expected) in [
        (
            "SELECT count(*) FROM mo_catalog.mo_tables WHERE reldatabase='app'",
            1,
        ),
        (
            "SELECT count(*) FROM mo_catalog.mo_columns WHERE att_database='app'",
            3,
        ),
        (
            "SELECT count(*) FROM mo_catalog.mo_indexes WHERE database_id > 100",
            1,
        ),
        (
            "SELECT count(*) FROM information_schema.schemata WHERE schema_name='app'",
            1,
        ),
        (
            "SELECT count(*) FROM information_schema.tables WHERE table_schema='app'",
            1,
        ),
        (
            "SELECT count(*) FROM information_schema.columns WHERE table_schema='app'",
            2,
        ),
    ] {
        assert_eq!(count(&mut session, statement), expected, "{statement}");
    }
    assert_eq!(count(&mut session, "SELECT count(*) FROM app.t"), 1);
    assert_eq!(
        count(
            &mut session,
            "SELECT count(*) FROM app.t {snapshot='cluster_copy'}"
        ),
        1
    );
    for row in sql(&mut session, "SHOW DATABASES").rows {
        for cell in row {
            if let Cell::Text(name) = cell {
                assert!(!name.starts_with("__mors_s"), "{name}");
            }
        }
    }

    drop(session);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    assert_eq!(
        count(
            &mut session,
            "SELECT count(*) FROM mo_catalog.mo_database WHERE datname='app'"
        ),
        1
    );
    assert_eq!(count(&mut session, "SELECT count(*) FROM app.t"), 1);
}

#[test]
fn table_snapshot_restore_preserves_siblings_and_survives_reopen() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE DATABASE app");
    sql(
        &mut session,
        "CREATE TABLE app.t(id INT PRIMARY KEY AUTO_INCREMENT, value VARCHAR(20), UNIQUE KEY u(value))",
    );
    sql(
        &mut session,
        "CREATE TABLE app.sibling(id INT PRIMARY KEY, value INT)",
    );
    sql(
        &mut session,
        "INSERT INTO app.t VALUES(1,'saved'),(NULL,'rows')",
    );
    sql(&mut session, "INSERT INTO app.sibling VALUES(1,10)");
    sql(&mut session, "CREATE SNAPSHOT app_t FOR TABLE app t");

    let shown = sql(&mut session, "SHOW SNAPSHOTS");
    assert_eq!(shown.rows.len(), 1);
    assert_eq!(shown.rows[0][0], Cell::Text("app_t".into()));
    assert!(matches!(shown.rows[0][1], Cell::Text(_)));
    assert_eq!(
        &shown.rows[0][2..],
        &[
            Cell::Text("table".into()),
            Cell::Text("sys".into()),
            Cell::Text("app".into()),
            Cell::Text("t".into()),
        ]
    );

    sql(&mut session, "DELETE FROM app.t");
    sql(&mut session, "INSERT INTO app.t VALUES(NULL,'later')");
    sql(&mut session, "UPDATE app.sibling SET value=20 WHERE id=1");
    assert_eq!(
        count(
            &mut session,
            "SELECT count(*) FROM app.t {snapshot='app_t'}"
        ),
        2
    );
    assert!(
        session
            .execute(
                "SELECT count(*) FROM app.sibling {snapshot='app_t'}",
                &[],
                false,
            )
            .is_err()
    );

    sql(&mut session, "RESTORE TABLE app.t{snapshot=\"app_t\"}");
    assert_eq!(
        sql(&mut session, "SELECT id,value FROM app.t ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Text("saved".into())],
            vec![Cell::Int(2), Cell::Text("rows".into())],
        ]
    );
    assert_eq!(
        sql(&mut session, "SELECT value FROM app.sibling").rows,
        vec![vec![Cell::Int(20)]]
    );
    sql(&mut session, "INSERT INTO app.t VALUES(NULL,'restored')");
    assert_eq!(
        count(
            &mut session,
            "SELECT count(*) FROM app.t WHERE id > 2 AND value='restored'"
        ),
        1
    );

    sql(&mut session, "DROP TABLE app.t");
    sql(&mut session, "RESTORE TABLE app.t{snapshot=\"app_t\"}");
    assert_eq!(count(&mut session, "SELECT count(*) FROM app.t"), 2);
    sql(&mut session, "DROP DATABASE app");
    sql(&mut session, "RESTORE TABLE app.t{snapshot=\"app_t\"}");
    assert_eq!(count(&mut session, "SELECT count(*) FROM app.t"), 2);
    assert_eq!(
        count(
            &mut session,
            "SELECT count(*) FROM app.t {snapshot='app_t'}"
        ),
        2
    );

    drop(session);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    assert_eq!(count(&mut session, "SELECT count(*) FROM app.t"), 2);
    assert_eq!(
        count(
            &mut session,
            "SELECT count(*) FROM app.t {snapshot='app_t'}"
        ),
        2
    );
    assert_eq!(
        count(
            &mut session,
            "SELECT count(*) FROM mo_catalog.mo_tables WHERE reldatabase='app'"
        ),
        1
    );
}

#[test]
fn cluster_restore_pairs_same_named_databases_with_their_tenant() {
    let mut fixture = Fixture::new();
    fixture
        .engine
        .as_ref()
        .unwrap()
        .create_tenant_namespace(5)
        .unwrap();
    let mut system = fixture.session();
    let mut tenant = fixture
        .engine
        .as_ref()
        .unwrap()
        .session_for_tenant(5)
        .unwrap();
    for session in [&mut system, &mut tenant] {
        sql(session, "CREATE DATABASE shared");
        sql(
            session,
            "CREATE TABLE shared.t(id INT PRIMARY KEY, value INT)",
        );
    }
    sql(&mut system, "INSERT INTO shared.t VALUES(1,10)");
    sql(&mut tenant, "INSERT INTO shared.t VALUES(1,20),(2,30)");
    sql(&mut system, "CREATE SNAPSHOT cluster_copy FOR CLUSTER");
    sql(&mut tenant, "CREATE DATABASE post_snapshot");
    sql(&mut system, "DELETE FROM shared.t");
    sql(&mut tenant, "DELETE FROM shared.t");

    sql(&mut system, "RESTORE CLUSTER{snapshot=\"cluster_copy\"}");
    assert_eq!(count(&mut system, "SELECT count(*) FROM shared.t"), 1);
    assert_eq!(count(&mut tenant, "SELECT count(*) FROM shared.t"), 2);
    assert_eq!(
        count(
            &mut tenant,
            "SELECT count(*) FROM mo_catalog.mo_database WHERE datname='post_snapshot'"
        ),
        0
    );
    assert_eq!(
        sql(
            &mut system,
            "SELECT account_id,datname FROM mo_catalog.mo_database WHERE datname='shared' ORDER BY account_id"
        )
        .rows,
        vec![
            vec![Cell::Int(0), Cell::Text("shared".into())],
            vec![Cell::Int(5), Cell::Text("shared".into())],
        ]
    );
    assert_eq!(
        count(
            &mut tenant,
            "SELECT count(*) FROM mo_catalog.mo_tables WHERE reldatabase='shared'"
        ),
        1
    );

    sql(&mut system, "BEGIN");
    sql(&mut system, "RESTORE CLUSTER{snapshot=\"cluster_copy\"}");
    sql(&mut system, "COMMIT");
    assert_eq!(count(&mut tenant, "SELECT count(*) FROM shared.t"), 2);

    drop(system);
    drop(tenant);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut system = fixture.session();
    let mut tenant = fixture
        .engine
        .as_ref()
        .unwrap()
        .session_for_tenant(5)
        .unwrap();
    assert_eq!(count(&mut system, "SELECT count(*) FROM shared.t"), 1);
    assert_eq!(count(&mut tenant, "SELECT count(*) FROM shared.t"), 2);
    assert_eq!(
        count(
            &mut tenant,
            "SELECT count(*) FROM shared.t {snapshot='cluster_copy'}"
        ),
        2
    );
    assert_eq!(
        count(
            &mut system,
            "SELECT count(*) FROM information_schema.columns WHERE table_schema='shared'"
        ),
        2
    );
}

#[test]
fn snapshot_ddl_rolls_back_and_rejects_unsupported_shapes_and_closure() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE DATABASE d");
    sql(&mut session, "USE d");
    sql(
        &mut session,
        "CREATE TABLE t(id INT PRIMARY KEY, value INT)",
    );
    sql(&mut session, "INSERT INTO t VALUES(1,10)");
    sql(&mut session, "BEGIN");
    sql(&mut session, "CREATE SNAPSHOT rolled_back FOR ACCOUNT sys");
    sql(&mut session, "ROLLBACK");
    assert!(
        session
            .execute(
                "SELECT count(*) FROM t {snapshot='rolled_back'}",
                &[],
                false,
            )
            .is_err()
    );
    sql(&mut session, "CREATE SNAPSHOT kept FOR ACCOUNT sys");
    sql(&mut session, "BEGIN");
    sql(&mut session, "DROP SNAPSHOT kept");
    sql(&mut session, "ROLLBACK");
    assert_eq!(
        count(&mut session, "SELECT count(*) FROM t {snapshot='kept'}"),
        1
    );

    for statement in [
        "SELECT count(*) FROM t a JOIN t b ON a.id=b.id {snapshot='kept'}",
        "SELECT count(*) FROM (SELECT * FROM t {snapshot='kept'}) q",
        "SELECT (SELECT count(*) FROM t) FROM t {snapshot='kept'}",
        "SELECT count(*) FROM t FOR SYSTEM_TIME AS OF 'kept'",
        "DELETE FROM t {snapshot='kept'}",
        "CREATE TABLE copied AS SELECT * FROM t {snapshot='kept'}",
    ] {
        assert!(
            session.execute(statement, &[], false).is_err(),
            "unexpected success: {statement}"
        );
    }
    assert_eq!(
        count(&mut session, "SELECT count(*) FROM t {snapshot='kept'}"),
        1
    );
    sql(&mut session, "CREATE VIEW v AS SELECT id FROM t");
    assert!(
        session
            .execute("CREATE SNAPSHOT has_view FOR ACCOUNT sys", &[], false)
            .is_err()
    );
    sql(&mut session, "DROP VIEW v");
    sql(&mut session, "CREATE SNAPSHOT has_view FOR ACCOUNT sys");
    sql(&mut session, "DROP SNAPSHOT has_view");
    sql(&mut session, "DROP SNAPSHOT kept");

    fixture
        .engine
        .as_ref()
        .unwrap()
        .create_tenant_namespace(5)
        .unwrap();
    let mut tenant = fixture
        .engine
        .as_ref()
        .unwrap()
        .session_for_tenant(5)
        .unwrap();
    assert_eq!(
        tenant
            .execute("CREATE SNAPSHOT denied FOR CLUSTER", &[], false)
            .unwrap_err()
            .code,
        20101
    );
}

#[test]
fn tenant_and_cross_account_restore_share_owner_boundaries_and_preserve_identity() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut sys = engine.session();
    create_account(&mut sys, "test_account");
    create_account(&mut sys, "test_account_2");
    let mut tenant = admin(engine, "test_account");
    let mut target = admin(engine, "test_account_2");

    sql(&mut tenant, "CREATE DATABASE app");
    sql(
        &mut tenant,
        "CREATE TABLE app.t(id INT PRIMARY KEY AUTO_INCREMENT, value VARCHAR(20), UNIQUE KEY u(value))",
    );
    sql(
        &mut tenant,
        "INSERT INTO app.t VALUES(1,'saved'),(NULL,'rows')",
    );
    sql(&mut target, "CREATE DATABASE target_only");
    sql(
        &mut target,
        "CREATE TABLE target_only.t(id INT PRIMARY KEY)",
    );
    sql(&mut target, "INSERT INTO target_only.t VALUES(1)");

    sql(&mut tenant, "CREATE ROLE limited");
    sql(
        &mut tenant,
        "CREATE USER worker IDENTIFIED BY 'synthetic' DEFAULT ROLE limited",
    );
    let identity = engine
        .internal_account_user("test_account", "worker", None)
        .unwrap()
        .unwrap()
        .session;
    let mut worker = engine.session_for_user(identity).unwrap();
    for statement in [
        "CREATE SNAPSHOT denied FOR ACCOUNT test_account",
        "SHOW SNAPSHOTS",
        "DROP SNAPSHOT IF EXISTS denied",
    ] {
        assert_eq!(
            worker.execute(statement, &[], false).unwrap_err().code,
            20101,
            "{statement}"
        );
    }
    let error = tenant
        .execute(
            "CREATE ACCOUNT forbidden ADMIN_NAME admin IDENTIFIED BY 'synthetic'",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!(error.code, 20101);
    assert_eq!(
        error.message,
        "internal error: do not have privilege to execute the statement"
    );

    sql(&mut tenant, "CREATE SNAPSHOT tenant_copy FOR ACCOUNT");
    sql(
        &mut sys,
        "CREATE SNAPSHOT system_copy FOR ACCOUNT test_account",
    );
    for statement in [
        "RESTORE DATABASE mo_catalog{snapshot=tenant_copy}",
        "RESTORE TABLE mo_catalog.mo_user{snapshot=tenant_copy}",
    ] {
        let error = tenant.execute(statement, &[], false).unwrap_err();
        assert_eq!(error.code, 20101, "{statement}");
        assert_eq!(
            error.message,
            "internal error: can't restore db: mo_catalog"
        );
    }
    let shown = sql(&mut tenant, "SHOW SNAPSHOTS");
    assert_eq!(shown.rows.len(), 2);
    assert!(
        shown
            .rows
            .iter()
            .all(|row| row[3] == Cell::Text("test_account".into()))
    );

    sql(&mut tenant, "DELETE FROM app.t");
    assert_eq!(
        count(
            &mut tenant,
            "SELECT count(*) FROM app.t {snapshot='tenant_copy'}"
        ),
        2
    );
    sql(&mut tenant, "RESTORE TABLE app.t{snapshot=\"tenant_copy\"}");
    assert_eq!(count(&mut tenant, "SELECT count(*) FROM app.t"), 2);

    sql(&mut tenant, "DELETE FROM app.t");
    sql(&mut tenant, "CREATE DATABASE post_tenant");
    sql(
        &mut tenant,
        "RESTORE ACCOUNT test_account{snapshot=\"tenant_copy\"}",
    );
    assert_eq!(count(&mut tenant, "SELECT count(*) FROM app.t"), 2);
    let error = tenant
        .execute("SELECT count(*) FROM post_tenant.missing", &[], false)
        .unwrap_err();
    assert_eq!(error.code, 1049);
    assert_eq!(error.message, "Unknown database post_tenant");
    assert_eq!(count(&mut worker, "SELECT 1"), 1);

    sql(&mut tenant, "DELETE FROM app.t");
    sql(&mut tenant, "CREATE DATABASE post_system");
    for (statement, object) in [
        ("RESTORE TABLE app.t{snapshot=\"system_copy\"}", "table"),
        ("RESTORE DATABASE app{snapshot=\"system_copy\"}", "database"),
    ] {
        let error = sys.execute(statement, &[], false).unwrap_err();
        assert_eq!(error.code, 20101);
        assert_eq!(
            error.message,
            format!("internal error: can't restore {object} from other account's snapshot")
        );
    }
    sql(
        &mut sys,
        "RESTORE ACCOUNT test_account{snapshot=\"system_copy\"}",
    );
    assert_eq!(count(&mut tenant, "SELECT count(*) FROM app.t"), 2);
    assert_eq!(
        tenant
            .execute("SELECT count(*) FROM post_system.missing", &[], false)
            .unwrap_err()
            .code,
        1049
    );

    let error = sys
        .execute(
            "RESTORE ACCOUNT test_account_2{snapshot=\"system_copy\"}",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!(error.code, 20101);
    assert_eq!(
        error.message,
        "internal error: accountName(test_account_2) does not match snapshot.accountName(test_account)"
    );
    assert_eq!(count(&mut target, "SELECT count(*) FROM target_only.t"), 1);

    sql(
        &mut sys,
        "RESTORE ACCOUNT test_account{snapshot=system_copy} TO ACCOUNT test_account_2",
    );
    for session in [&mut tenant, &mut target] {
        assert_eq!(count(session, "SELECT count(*) FROM app.t"), 2);
        assert_eq!(
            sql(session, "SELECT value FROM app.t WHERE id=2").rows,
            vec![vec![Cell::Text("rows".into())]]
        );
        assert_eq!(
            sql(session, "SELECT id FROM app.t WHERE value='saved'").rows,
            vec![vec![Cell::Int(1)]]
        );
    }
    assert_eq!(
        target
            .execute("SELECT count(*) FROM target_only.t", &[], false)
            .unwrap_err()
            .code,
        1049
    );
    assert_eq!(
        count(
            &mut tenant,
            "SELECT count(*) FROM app.t {snapshot='tenant_copy'}"
        ),
        2
    );

    sql(&mut target, "CREATE DATABASE target_only");
    sql(
        &mut target,
        "CREATE TABLE target_only.t(id INT PRIMARY KEY)",
    );
    sql(&mut target, "INSERT INTO target_only.t VALUES(1)");
    sql(
        &mut target,
        "SET GLOBAL protected_databases = 'target_only'",
    );
    let error = sys
        .execute(
            "RESTORE ACCOUNT test_account{snapshot=system_copy} TO ACCOUNT test_account_2",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!(error.code, 20101);
    assert_eq!(count(&mut target, "SELECT count(*) FROM target_only.t"), 1);
    assert_eq!(count(&mut target, "SELECT count(*) FROM app.t"), 2);

    drop((sys, tenant, target, worker));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    let mut sys = engine.session();
    let mut tenant = admin(engine, "test_account");
    let mut target = admin(engine, "test_account_2");
    assert_eq!(count(&mut tenant, "SELECT count(*) FROM app.t"), 2);
    assert_eq!(count(&mut target, "SELECT count(*) FROM app.t"), 2);
    assert_eq!(
        count(
            &mut tenant,
            "SELECT count(*) FROM app.t {snapshot='tenant_copy'}"
        ),
        2
    );
    assert_eq!(
        count(
            &mut sys,
            "SELECT count(*) FROM mo_catalog.mo_tables WHERE reldatabase='app'"
        ),
        2
    );
    sql(&mut sys, "DROP SNAPSHOT system_copy");
    sql(&mut tenant, "DROP SNAPSHOT tenant_copy");
}
