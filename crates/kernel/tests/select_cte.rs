mod common;

use common::{Fixture, sql};
use mors_kernel::engine::Cell;

#[test]
fn nonrecursive_select_ctes_are_shared_by_joins_and_scalar_subqueries() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE supplier(s_suppkey INT PRIMARY KEY, s_name VARCHAR(20))",
    );
    sql(
        &mut session,
        "CREATE TABLE lineitem(l_suppkey INT, l_extendedprice DECIMAL(15,2), l_discount DECIMAL(15,2), l_shipdate DATE)",
    );
    sql(
        &mut session,
        "INSERT INTO supplier VALUES(1,'one'),(2,'two')",
    );
    sql(
        &mut session,
        "INSERT INTO lineitem VALUES(1,100.00,0.10,'1995-12-15'),(1,50.00,0.00,'1995-12-16'),(2,80.00,0.00,'1995-12-15'),(2,999.00,0.00,'1994-01-01')",
    );
    let reply = sql(
        &mut session,
        "WITH revenue0 AS (SELECT l_suppkey AS supplier_no,sum(l_extendedprice*(1-l_discount)) AS total_revenue FROM lineitem WHERE l_shipdate>=DATE '1995-12-01' AND l_shipdate<DATE '1995-12-01'+INTERVAL '3' MONTH GROUP BY l_suppkey) SELECT s_suppkey,s_name,total_revenue FROM supplier,revenue0 WHERE s_suppkey=supplier_no AND total_revenue=(SELECT max(total_revenue) FROM revenue0) ORDER BY s_suppkey",
    );
    assert_eq!(
        reply.rows,
        vec![vec![
            Cell::Int(1),
            Cell::Text("one".into()),
            Cell::Decimal("140.0000".into()),
        ]]
    );
}

#[test]
fn direct_recursive_cte_locking_read_reports_the_matrixone_diagnostic() {
    let f = Fixture::new();
    let mut s = f.session();
    sql(&mut s, "CREATE TABLE tree(id INT PRIMARY KEY,parent INT)");
    sql(&mut s, "INSERT INTO tree VALUES (1,0),(2,1),(3,2)");
    let cte = "WITH RECURSIVE walk AS (SELECT id,parent FROM tree WHERE id=1 UNION ALL SELECT t.id,t.parent FROM tree t JOIN walk ON t.parent=walk.id)";
    for prepare in [false, true] {
        let error = s
            .execute(
                &format!("{cte} SELECT * FROM walk FOR UPDATE"),
                &[],
                prepare,
            )
            .unwrap_err();
        assert_eq!(
            (error.code, error.state, error.message.as_str()),
            (
                20105,
                "HY000",
                "not supported: SELECT ... FOR UPDATE on a recursive CTE"
            )
        );
    }
    for query in [
        format!("{cte} SELECT * FROM walk"),
        format!("{cte} SELECT id FROM tree FOR UPDATE"),
        "WITH RECURSIVE walk AS (SELECT id FROM tree) SELECT * FROM walk FOR UPDATE".into(),
        "WITH RECURSIVE walk AS (SELECT id FROM tree UNION ALL SELECT id FROM default.walk) SELECT * FROM walk FOR UPDATE".into(),
        "WITH RECURSIVE walk AS (SELECT id FROM tree UNION ALL SELECT t.id FROM tree t LEFT JOIN walk ON t.id=walk.id) SELECT * FROM walk FOR UPDATE".into(),
        "WITH RECURSIVE walk AS (SELECT id FROM walk UNION ALL SELECT id FROM walk) SELECT * FROM walk FOR UPDATE".into(),
    ] {
        let error = s.execute(&query, &[], false).unwrap_err();
        assert_eq!((error.code, error.state), (1235, "0A000"), "{query}");
    }
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM tree").rows,
        vec![vec![Cell::Int(3)]]
    );
}

#[test]
fn ordinary_cte_preparation_and_execution_keep_parameters() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE cte_source(id INT)");
    sql(&mut session, "INSERT INTO cte_source VALUES (1),(2),(3)");
    let query = "WITH c AS (SELECT id FROM cte_source WHERE id > ?) SELECT id FROM c ORDER BY id";
    assert_eq!(session.execute(query, &[], true).unwrap().parameters, 1);
    assert_eq!(
        session.execute(query, &[Cell::Int(1)], false).unwrap().rows,
        vec![vec![Cell::Int(2)], vec![Cell::Int(3)]]
    );
}

#[test]
fn cte_parameter_expansion_rejects_lost_duplicated_or_reordered_values() {
    let fixture = Fixture::new();
    let mut session = fixture.engine.as_ref().unwrap().session();
    for query in [
        "WITH c AS (SELECT ? AS n) SELECT 1",
        "WITH c AS (SELECT ? AS n) SELECT a.n FROM c a, c b",
        "WITH a AS (SELECT ? AS n), b AS (SELECT ? AS n) SELECT b.n,a.n FROM b,a",
    ] {
        assert!(session.execute(query, &[], true).is_err(), "{query}");
    }
    let query = "WITH c AS (SELECT ? AS n) SELECT n FROM c";
    session.execute(query, &[], true).unwrap();
    assert_eq!(
        session.execute(query, &[Cell::Int(9)], false).unwrap().rows,
        vec![vec![Cell::Int(9)]]
    );
}

#[test]
fn cte_declarations_bind_and_reauthorize_even_when_unreferenced() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE DATABASE cte_auth",
        "CREATE TABLE cte_auth.secret(id INT)",
        "CREATE TABLE default.secret(id INT)",
        "INSERT INTO cte_auth.secret VALUES (7)",
        "CREATE TABLE cte_auth.dst(id INT)",
        "INSERT INTO cte_auth.dst VALUES (1)",
        "CREATE ROLE cte_reader",
        "CREATE ROLE cte_consumer",
        "CREATE USER cte_user IDENTIFIED BY 'synthetic' DEFAULT ROLE cte_reader",
        "CREATE USER cte_other IDENTIFIED BY 'synthetic' DEFAULT ROLE cte_consumer",
        "GRANT CREATE VIEW ON DATABASE cte_auth TO cte_reader",
        "GRANT UPDATE ON TABLE cte_auth.dst TO cte_reader",
        "GRANT SELECT ON TABLE cte_auth.dst TO cte_reader",
    ] {
        sql(&mut admin, statement);
    }
    let identity = engine
        .internal_account_user("sys", "cte_user", None)
        .unwrap()
        .unwrap();
    let mut reader = engine.session_for_user(identity.session).unwrap();
    let identity = engine
        .internal_account_user("sys", "cte_other", None)
        .unwrap()
        .unwrap();
    let mut consumer = engine.session_for_user(identity.session).unwrap();
    let unused = "WITH x AS (SELECT id FROM cte_auth.secret) SELECT 1";
    let used = "WITH x AS (SELECT id FROM cte_auth.secret) SELECT id FROM x";
    let chain = "WITH x AS (SELECT id FROM cte_auth.secret), y AS (SELECT id FROM x) SELECT 1";
    let nested = "WITH x AS (SELECT (SELECT id FROM cte_auth.secret) AS n) SELECT 1";
    let update = "WITH x AS (SELECT id FROM cte_auth.secret) UPDATE cte_auth.dst SET id=2";
    // A preceding CTE shadows the table with the same name. A later CTE is
    // not visible early, so its missing relation must still fail binding.
    assert_eq!(
        sql(
            &mut reader,
            "WITH secret AS (SELECT 1 AS id), y AS (SELECT id FROM secret) SELECT id FROM y"
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
    assert!(
        reader
            .execute(
                "WITH x AS (SELECT id FROM later), later AS (SELECT 1 AS id) SELECT 1",
                &[],
                false
            )
            .is_err()
    );
    for query in [unused, used, chain, nested, update] {
        for prepare in [false, true] {
            assert!(reader.execute(query, &[], prepare).is_err(), "{query}");
        }
    }
    assert!(
        reader
            .execute(&format!("PREPARE p FROM '{unused}'"), &[], false)
            .is_err()
    );
    let create =
        "CREATE VIEW cte_auth.v AS WITH x AS (SELECT id FROM cte_auth.secret) SELECT 1 AS value";
    assert!(reader.execute(create, &[], false).is_err());
    sql(
        &mut admin,
        "GRANT SELECT ON TABLE cte_auth.secret TO cte_reader",
    );
    for query in [unused, used, chain, nested] {
        reader.execute(query, &[], true).unwrap();
        assert_eq!(sql(&mut reader, query).rows.len(), 1);
    }
    sql(&mut reader, update);
    assert_eq!(
        sql(&mut admin, "SELECT id FROM cte_auth.dst").rows,
        vec![vec![Cell::Int(2)]]
    );
    sql(&mut reader, &format!("PREPARE p FROM '{unused}'"));
    sql(&mut reader, create);
    sql(&mut admin, "GRANT SELECT ON VIEW cte_auth.v TO cte_reader");
    sql(
        &mut admin,
        "GRANT SELECT ON VIEW cte_auth.v TO cte_consumer",
    );
    assert_eq!(
        sql(&mut reader, "SELECT * FROM cte_auth.v").rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(&mut consumer, "SELECT * FROM cte_auth.v").rows,
        vec![vec![Cell::Int(1)]]
    );
    sql(&mut reader, "SET view_security_type = 'INVOKER'");
    sql(
        &mut reader,
        "CREATE VIEW cte_auth.vi AS WITH x AS (SELECT id FROM cte_auth.secret) SELECT 1 AS value",
    );
    sql(
        &mut admin,
        "GRANT SELECT ON VIEW cte_auth.vi TO cte_consumer",
    );
    assert!(
        consumer
            .execute("SELECT * FROM cte_auth.vi", &[], false)
            .is_err()
    );
    sql(
        &mut admin,
        "GRANT SELECT ON TABLE cte_auth.secret TO cte_consumer",
    );
    assert_eq!(
        sql(&mut consumer, "SELECT * FROM cte_auth.vi").rows,
        vec![vec![Cell::Int(1)]]
    );
    sql(
        &mut admin,
        "REVOKE SELECT ON TABLE cte_auth.secret FROM cte_consumer",
    );
    assert!(
        consumer
            .execute("SELECT * FROM cte_auth.vi", &[], false)
            .is_err()
    );
    for query in [
        "WITH x AS (SELECT id FROM cte_auth.missing) SELECT 1",
        "WITH x AS (SELECT missing FROM cte_auth.secret) SELECT 1",
        "WITH x AS (SELECT SUM(true) AS v FROM cte_auth.secret) SELECT 1",
        "WITH RECURSIVE x AS (SELECT id FROM cte_auth.secret) SELECT 1",
        "WITH x AS (SELECT id FROM cte_auth.secret), x AS (SELECT 1) SELECT 1",
        "WITH x AS (SELECT 1) SELECT * FROM (WITH x AS (SELECT id FROM cte_auth.secret) SELECT * FROM x) q",
    ] {
        assert!(reader.execute(query, &[], false).is_err(), "{query}");
        assert!(reader.execute(query, &[], true).is_err(), "{query}");
    }
    sql(
        &mut admin,
        "REVOKE SELECT ON TABLE cte_auth.secret FROM cte_reader",
    );
    for query in [
        unused,
        used,
        chain,
        nested,
        update,
        "EXECUTE p",
        "SELECT * FROM cte_auth.v",
    ] {
        assert!(reader.execute(query, &[], false).is_err(), "{query}");
    }
    assert!(
        consumer
            .execute("SELECT * FROM cte_auth.v", &[], false)
            .is_err()
    );

    sql(&mut admin, "BEGIN");
    sql(&mut admin, "CREATE TABLE cte_auth.tx_only (id INT)");
    let transaction_query = "WITH c AS (SELECT id FROM cte_auth.tx_only) SELECT 1";
    assert_eq!(
        sql(&mut admin, transaction_query).rows,
        vec![vec![Cell::Int(1)]]
    );
    sql(&mut admin, "ROLLBACK");
    assert!(admin.execute(transaction_query, &[], false).is_err());
}

#[test]
fn cte_declaration_authorization_is_scoped_to_the_tenant() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut system = engine.session();
    for account in ["cte_a", "cte_b"] {
        sql(
            &mut system,
            &format!("CREATE ACCOUNT {account} ADMIN_NAME admin IDENTIFIED BY 'synthetic'"),
        );
    }
    let session = |account: &str| {
        let tenant = engine
            .internal_account_admin(account, "admin")
            .unwrap()
            .unwrap()
            .tenant;
        engine.session_for_tenant(tenant).unwrap()
    };
    let mut a = session("cte_a");
    let mut b = session("cte_b");
    for admin in [&mut a, &mut b] {
        for statement in [
            "CREATE TABLE default.t(id INT)",
            "CREATE ROLE reader",
            "CREATE USER reader_user IDENTIFIED BY 'synthetic' DEFAULT ROLE reader",
        ] {
            sql(admin, statement);
        }
    }
    sql(&mut a, "GRANT SELECT ON TABLE default.t TO reader");
    let reader = |account: &str| {
        let identity = engine
            .internal_account_user(account, "reader_user", None)
            .unwrap()
            .unwrap();
        engine.session_for_user(identity.session).unwrap()
    };
    let mut reader_a = reader("cte_a");
    let mut reader_b = reader("cte_b");
    let query = "WITH c AS (SELECT id FROM default.t) SELECT 1";
    assert_eq!(sql(&mut reader_a, query).rows, vec![vec![Cell::Int(1)]]);
    assert!(reader_b.execute(query, &[], false).is_err());
    sql(&mut b, "GRANT SELECT ON TABLE default.t TO reader");
    assert_eq!(sql(&mut reader_b, query).rows, vec![vec![Cell::Int(1)]]);
    sql(&mut a, "REVOKE SELECT ON TABLE default.t FROM reader");
    assert!(reader_a.execute(query, &[], false).is_err());
    assert_eq!(sql(&mut reader_b, query).rows, vec![vec![Cell::Int(1)]]);
}
