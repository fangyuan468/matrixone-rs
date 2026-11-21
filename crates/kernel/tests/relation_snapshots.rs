mod common;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};

fn count(session: &mut mors_kernel::engine::Session, statement: &str) -> i64 {
    let reply = sql(session, statement);
    assert_eq!(reply.rows.len(), 1, "{statement}");
    assert_eq!(reply.rows[0].len(), 1, "{statement}");
    match reply.rows[0][0] {
        Cell::Int(value) => value,
        ref other => panic!("unexpected count for {statement}: {other:?}"),
    }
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
