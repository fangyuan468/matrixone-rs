use super::route;

use crate::batch::lease::Budget;
use crate::engine::{Engine, Session};
use crate::types::{Cell, Reply};

fn sql(session: &mut Session, statement: &str) -> Reply {
    session
        .execute(statement, &[], false)
        .unwrap_or_else(|error| panic!("{statement}: {error:?}"))
}

fn test_path(name: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "mors-b3-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
    ))
}

#[test]
fn w4_p1d2_order_by_resolves_projection_before_source() {
    use super::physical::TEST_SPOOL_MATERIALIZATIONS;

    let engine = Engine::open(&test_path("cte-order-alias")).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    for statement in [
        "CREATE TABLE source_rows (k INT, p DECIMAL(15,2), d DECIMAL(15,2), dt DATE)",
        "CREATE TABLE sellers (k INT, name VARCHAR(50), address VARCHAR(80), phone VARCHAR(25))",
        "INSERT INTO source_rows VALUES (1,18.00,0.00,'1995-12-01'), (2,18.00,0.00,'1995-12-01')",
        "INSERT INTO sellers VALUES (1,'z','address one','1'), (2,'a','address two','2')",
    ] {
        sql(&mut session, statement);
    }
    for (projection, ordering) in [
        ("s.k AS actual_k, s.name AS k", "k"),
        ("s.k AS actual_k, s.name AS k", "(k)"),
        ("s.k AS name, s.name", "(name) ASC"),
    ] {
        let query = format!(
            "WITH revenue AS (SELECT k AS supplier_no, SUM(p * (1 - d)) AS total_revenue FROM source_rows WHERE dt >= DATE '1995-12-01' AND dt < DATE '1995-12-01' + INTERVAL '3' MONTH GROUP BY k) SELECT {projection}, s.address, s.phone, r.total_revenue FROM sellers s, revenue r WHERE s.k = r.supplier_no AND r.total_revenue = (SELECT MAX(total_revenue) FROM revenue) ORDER BY {ordering}"
        );

        let expected = sql(&mut session, &query);
        assert_eq!(expected.rows[0][0], Cell::Int(2));

        {
            TEST_SPOOL_MATERIALIZATIONS.set(0);
            assert_eq!(sql(&mut session, &query).rows, expected.rows);
        }
    }
}

#[test]
fn w4_p1f3_column_memo_eviction_rescans() {
    let engine = Engine::open(&test_path("cte-source-rescan")).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    sql(&mut session, "CREATE TABLE wide(k INT, pad TEXT)");
    sql(
        &mut session,
        "INSERT INTO wide SELECT result, REPEAT('x',30000) FROM generate_series(1,90) g",
    );
    let query = "WITH a AS (SELECT k,pad FROM wide) SELECT (SELECT SUM(k) FROM a), OCTET_LENGTH((SELECT REPLACE(REPEAT('a',30000),'a',REPEAT('b',60)))), (SELECT SUM(k+0) FROM a)";

    let expected = sql(&mut session, query).rows;
    assert_eq!(sql(&mut session, query).rows, expected);
}

#[test]
fn w4_p1d2_real_sql_shared_spool() {
    use super::physical::TEST_SPOOL_MATERIALIZATIONS;
    let engine = Engine::open(&test_path("cte-shared")).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    for ddl in [
        "CREATE TABLE source_rows (k INT, p DECIMAL(15,2), d DECIMAL(15,2), dt DATE)",
        "CREATE TABLE sellers (k INT, name VARCHAR(50), address VARCHAR(80), phone VARCHAR(25))",
    ] {
        sql(&mut session, ddl);
    }
    let statement = "WITH revenue AS (SELECT k AS supplier_no, SUM(p * (1 - d)) AS total_revenue FROM source_rows WHERE dt >= DATE '1995-12-01' AND dt < DATE '1995-12-01' + INTERVAL '3' MONTH GROUP BY k) SELECT s.k, s.name, s.address, s.phone, r.total_revenue FROM sellers s, revenue r WHERE s.k = r.supplier_no AND r.total_revenue = (SELECT MAX(total_revenue) FROM revenue) ORDER BY s.k";

    let empty = sql(&mut session, statement);
    assert!(empty.rows.is_empty());
    {
        crate::exec_guard::clear_physical_select_count();
        TEST_SPOOL_MATERIALIZATIONS.set(0);
        let actual = sql(&mut session, statement);
        assert_eq!(crate::exec_guard::physical_select_count(), 1);
        assert_eq!(actual.rows, empty.rows);
        assert_eq!(
            serde_json::to_value(&actual.columns).unwrap(),
            serde_json::to_value(&empty.columns).unwrap()
        );
        assert_eq!(TEST_SPOOL_MATERIALIZATIONS.get(), 1);
    }

    for insert in [
        "INSERT INTO sellers VALUES (1,'one','address one','123'), (1,'duplicate','addr','456'), (2,'two','address two','789'), (3,NULL,'address','000')",
        "INSERT INTO source_rows VALUES (1, 20.00, 0.10, '1995-12-01'), (2, 18.00, 0.00, '1996-02-29'), (3, NULL, 0.00, '1996-01-01'), (NULL, 10.00, 0.00, '1996-01-01'), (1, 100.00, 0.00, '1996-03-01')",
    ] {
        sql(&mut session, insert);
    }
    {
        use crate::rocks::ReadableDatabase;
        use crate::storage::{
            View,
            column_layout::{SealBudget, try_auto_seal_table},
        };
        let db = engine.test_db();
        let source = {
            let snapshot = db.begin_read().unwrap();
            let view = View::Read(&snapshot, 0, None);
            let _access = view.column_access();
            view.schema("default.source_rows").unwrap()
        };
        assert!(
            try_auto_seal_table(
                db,
                0,
                source.id.unwrap(),
                &source.primary,
                1,
                16 * 1024 * 1024,
                SealBudget {
                    max_rows: 10,
                    max_bytes: 16 * 1024 * 1024,
                    max_blocks: 1
                }
            )
            .unwrap()
            .is_some()
        );
    }
    let legacy = sql(&mut session, statement);
    let expected = [
        (1, "one", "address one", "123"),
        (1, "duplicate", "addr", "456"),
        (2, "two", "address two", "789"),
    ];
    for (row, (id, name, address, phone)) in legacy.rows.iter().zip(expected) {
        assert_eq!(
            &row[..4],
            [
                Cell::Int(id),
                Cell::Text(name.into()),
                Cell::Text(address.into()),
                Cell::Text(phone.into()),
            ]
        );
        assert!(matches!(&row[4], Cell::Decimal(value) if value.parse::<f64>() == Ok(18.0)));
    }
    assert_eq!(legacy.rows.len(), expected.len());
    assert_eq!(
        legacy
            .columns
            .iter()
            .map(|column| column.name.as_str())
            .collect::<Vec<_>>(),
        ["k", "name", "address", "phone", "total_revenue"],
    );
    {
        crate::exec_guard::clear_physical_select_count();
        TEST_SPOOL_MATERIALIZATIONS.set(0);
        let parent = Budget::new(128 * 1024 * 1024);
        route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = Some(parent.clone()));
        crate::exec_guard::reset_stats();
        let actual = sql(&mut session, statement);
        assert_eq!(crate::exec_guard::physical_select_count(), 1);
        assert_eq!(actual.rows, legacy.rows);
        assert_eq!(
            serde_json::to_value(&actual.columns).unwrap(),
            serde_json::to_value(&legacy.columns).unwrap()
        );
        assert_eq!(
            serde_json::to_value(&actual.result_schema).unwrap(),
            serde_json::to_value(&legacy.result_schema).unwrap()
        );
        assert_eq!(TEST_SPOOL_MATERIALIZATIONS.get(), 1);
        assert_eq!(parent.used(), 0);
        route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = None);
    }
    sql(
        &mut session,
        "CREATE VIEW source_view AS SELECT k,p,d,dt FROM source_rows",
    );
    let through_view = statement.replace("FROM source_rows WHERE", "FROM source_view WHERE");
    {
        let parent = Budget::new(128 * 1024 * 1024);
        route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = Some(parent.clone()));
        TEST_SPOOL_MATERIALIZATIONS.set(0);
        crate::execute::TEST_DERIVED_EXECUTIONS
            .with(|trace| *trace.borrow_mut() = Some(Vec::new()));
        let actual = sql(&mut session, &through_view);
        let executions = crate::execute::TEST_DERIVED_EXECUTIONS
            .with(|trace| trace.borrow_mut().take().unwrap());
        // The scalar consumer requires preserved order and cannot reuse
        // the join input that allowed reordering. Views are not spoolable.
        let mut orders: Vec<_> = executions
            .iter()
            .filter(|(query, _)| query.contains("FROM source_view"))
            .map(|(_, preserve_order)| *preserve_order)
            .collect();
        orders.sort_unstable();
        assert_eq!(orders, [false, true], "{executions:?}");
        route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = None);
        assert_eq!(actual.rows, legacy.rows);
        assert_eq!(
            serde_json::to_value(actual.columns).unwrap(),
            serde_json::to_value(&legacy.columns).unwrap()
        );
        assert_eq!(TEST_SPOOL_MATERIALIZATIONS.get(), 0);
        assert!(parent.peak() > 0);
        assert_eq!(parent.used(), 0);
    }
    let unqualified = "WITH revenue AS (SELECT k AS supplier_no, SUM(p * (1 - d)) AS total_revenue FROM source_rows WHERE dt >= DATE '1995-12-01' AND dt < DATE '1995-12-01' + INTERVAL '3' MONTH GROUP BY k) SELECT k, name, address, phone, total_revenue FROM sellers, revenue WHERE k = supplier_no AND total_revenue = (SELECT MAX(total_revenue) FROM revenue) ORDER BY k";

    let expected = sql(&mut session, unqualified);
    {
        TEST_SPOOL_MATERIALIZATIONS.set(0);
        crate::exec_guard::clear_physical_select_count();
        let actual = sql(&mut session, unqualified);
        assert_eq!(crate::exec_guard::physical_select_count(), 1);
        assert_eq!(actual.rows, expected.rows);
        assert_eq!(
            serde_json::to_value(&actual.columns).unwrap(),
            serde_json::to_value(&expected.columns).unwrap()
        );
        assert_eq!(TEST_SPOOL_MATERIALIZATIONS.get(), 1);
    }
    let with_limit = format!("{statement} LIMIT 1");

    let expected = sql(&mut session, &with_limit);

    TEST_SPOOL_MATERIALIZATIONS.set(0);
    crate::exec_guard::clear_physical_select_count();
    let actual = sql(&mut session, &with_limit);
    assert_eq!(actual.rows, expected.rows);
    assert_eq!(crate::exec_guard::physical_select_count(), 1);
    assert_eq!(TEST_SPOOL_MATERIALIZATIONS.get(), 1);

    let with_plus = statement.replace("p * (1 - d)", "p + d");

    let expected = sql(&mut session, &with_plus);

    TEST_SPOOL_MATERIALIZATIONS.set(0);
    crate::exec_guard::clear_physical_select_count();
    assert_eq!(sql(&mut session, &with_plus).rows, expected.rows);
    assert_eq!(crate::exec_guard::physical_select_count(), 1);
    assert_eq!(TEST_SPOOL_MATERIALIZATIONS.get(), 1);

    let parent = Budget::new(128 * 1024 * 1024);
    route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = Some(parent.clone()));
    let cancel = session.cancel.clone();
    route::TEST_READ_HOOK.with(|slot| {
        let cancel = cancel.clone();
        *slot.borrow_mut() = Some(Box::new(move |_| {
            cancel.store(true, std::sync::atomic::Ordering::Release)
        }));
    });
    assert_eq!(
        session.execute(statement, &[], false).unwrap_err().code,
        1317
    );
    assert_eq!(parent.used(), 0);
    route::TEST_READ_HOOK.with(|slot| *slot.borrow_mut() = None);
    cancel.store(false, std::sync::atomic::Ordering::Release);
    route::TEST_READ_ERROR.set(true);
    assert_eq!(
        session.execute(statement, &[], false).unwrap_err().code,
        1205
    );
    assert_eq!(parent.used(), 0);
    route::TEST_READ_ERROR.set(false);
    let small = Budget::new(256);
    route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = Some(small.clone()));
    assert_eq!(
        session.execute(statement, &[], false).unwrap_err().code,
        1037
    );
    assert_eq!(small.used(), 0);
    route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = None);
    assert_eq!(sql(&mut session, statement).rows, legacy.rows);

    sql(&mut session, "CREATE ROLE cte_reader");
    sql(
        &mut session,
        "CREATE USER cte_user IDENTIFIED BY 'synthetic' DEFAULT ROLE cte_reader",
    );
    sql(
        &mut session,
        "GRANT SELECT ON TABLE default.source_rows TO cte_reader",
    );
    let identity = engine
        .internal_account_user("sys", "cte_user", None)
        .unwrap()
        .unwrap()
        .session;
    let mut reader = engine.session_for_user(identity).unwrap();
    TEST_SPOOL_MATERIALIZATIONS.set(0);
    assert_eq!(
        reader.execute(statement, &[], false).unwrap_err().code,
        20101
    );
    assert_eq!(TEST_SPOOL_MATERIALIZATIONS.get(), 0);
    sql(
        &mut session,
        "GRANT SELECT ON TABLE default.sellers TO cte_reader",
    );
    crate::exec_guard::clear_physical_select_count();
    assert_eq!(sql(&mut reader, statement).rows, legacy.rows);
    assert_eq!(crate::exec_guard::physical_select_count(), 1);
    sql(
        &mut session,
        "REVOKE SELECT ON TABLE default.source_rows FROM cte_reader",
    );
    TEST_SPOOL_MATERIALIZATIONS.set(0);
    assert_eq!(
        reader.execute(statement, &[], false).unwrap_err().code,
        20101
    );
    assert_eq!(TEST_SPOOL_MATERIALIZATIONS.get(), 0);

    let mut rr = engine.session();
    let mut rc = engine.session();
    sql(
        &mut rc,
        "SET SESSION transaction_isolation = 'READ-COMMITTED'",
    );
    sql(&mut rr, "BEGIN");
    sql(&mut rc, "BEGIN");
    TEST_SPOOL_MATERIALIZATIONS.set(0);
    assert_eq!(sql(&mut rr, statement).rows, legacy.rows);
    assert_eq!(TEST_SPOOL_MATERIALIZATIONS.get(), 1);
    TEST_SPOOL_MATERIALIZATIONS.set(0);
    assert_eq!(sql(&mut rc, statement).rows, legacy.rows);
    assert_eq!(TEST_SPOOL_MATERIALIZATIONS.get(), 1);
    sql(
        &mut session,
        "INSERT INTO source_rows VALUES (3, 50.00, 0.00, '1996-01-01')",
    );
    assert_eq!(sql(&mut rr, statement).rows, legacy.rows);
    TEST_SPOOL_MATERIALIZATIONS.set(0);
    let fresh = sql(&mut rc, statement);
    assert_eq!(TEST_SPOOL_MATERIALIZATIONS.get(), 1);
    assert_eq!(fresh.rows.len(), 1);

    assert_eq!(sql(&mut rc, statement).rows, fresh.rows);

    sql(&mut rr, "ROLLBACK");
    sql(&mut rc, "ROLLBACK");
    let mut private_session = engine.session();
    sql(&mut private_session, "BEGIN");
    sql(
        &mut private_session,
        "INSERT INTO source_rows VALUES (2, 100.00, 0.00, '1996-01-01')",
    );
    TEST_SPOOL_MATERIALIZATIONS.set(0);
    let private = sql(&mut private_session, statement);
    assert_eq!(TEST_SPOOL_MATERIALIZATIONS.get(), 1);

    assert_eq!(sql(&mut private_session, statement).rows, private.rows);

    sql(&mut private_session, "ROLLBACK");

    sql(
        &mut session,
        "INSERT INTO source_rows VALUES (NULL, 200.00, 0.00, '1996-01-01')",
    );

    assert!(sql(&mut session, statement).rows.is_empty());

    assert!(sql(&mut session, statement).rows.is_empty());
    sql(&mut session, "DROP TABLE sellers");
    TEST_SPOOL_MATERIALIZATIONS.set(0);
    assert_eq!(
        session.execute(statement, &[], false).unwrap_err().code,
        1146
    );
    assert_eq!(TEST_SPOOL_MATERIALIZATIONS.get(), 0);
}

#[test]
fn w4_p1c3_inner_binding_tracks_instances_and_rejects_unbound_names() {
    use sqlparser::ast::{Expr, SetExpr, Statement};
    let Statement::Query(query) =
        crate::sql::parse("SELECT a.id = b.id, b.id = c.id FROM t AS a, t AS b, t AS c").unwrap()
    else {
        panic!("expected query");
    };
    let SetExpr::Select(select) = *query.body else {
        panic!("expected select");
    };
    let mut relation_schema = super::schema(vec![crate::types::Kind::Int]);
    relation_schema.fields[0].name = "id".into();
    let inputs = select
        .from
        .iter()
        .map(|source| (source.relation.clone(), relation_schema.clone()))
        .collect::<Vec<_>>();
    let mut expressions = select
        .projection
        .iter()
        .map(|item| match item {
            sqlparser::ast::SelectItem::UnnamedExpr(expr) => expr.clone(),
            _ => panic!("expected expression"),
        })
        .collect::<Vec<_>>();
    let ranges = crate::bind::columns::bind_inner_slots(&inputs, &mut expressions).unwrap();
    assert_eq!(ranges, vec![0..1, 1..2, 2..3]);
    assert_eq!(
        expressions[0].to_string(),
        "[__mors_join_0] = [__mors_join_1]"
    );
    assert_eq!(
        expressions[1].to_string(),
        "[__mors_join_1] = [__mors_join_2]"
    );
    let mut ambiguous = [Expr::Identifier(sqlparser::ast::Ident::new("id"))];
    assert!(crate::bind::columns::bind_inner_slots(&inputs, &mut ambiguous).is_err());
    let mut forged = [Expr::Identifier(sqlparser::ast::Ident::new(
        "__mors_join_0",
    ))];
    assert!(crate::bind::columns::bind_inner_slots(&inputs, &mut forged).is_err());
    let mut repeated = inputs.clone();
    repeated[1].0 = repeated[0].0.clone();
    assert!(crate::bind::columns::bind_inner_slots(&repeated, &mut []).is_err());
}

#[test]
fn user_column_prefixes_cannot_forge_or_shadow_internal_slots() {
    let path = test_path("bound-slot-origin");
    let engine = Engine::open(&path).unwrap();
    let mut s = engine.session();
    sql(
        &mut s,
        "CREATE TABLE internal_names(id INT PRIMARY KEY, __mors_join_0 INT, __mors_window_0 INT, __mors_outer_0 INT)",
    );
    sql(
        &mut s,
        "INSERT INTO internal_names VALUES(1,22,33,44),(2,23,34,45)",
    );
    for q in [
        "SELECT __mors_join_0 FROM internal_names ORDER BY id",
        "SELECT `__mors_join_0` FROM internal_names ORDER BY id",
        "SELECT l.__mors_join_0 FROM internal_names l JOIN internal_names r ON l.id=r.id ORDER BY l.id",
        "SELECT x.__mors_join_0 FROM (SELECT __mors_join_0 FROM internal_names) x ORDER BY x.__mors_join_0",
    ] {
        assert_eq!(
            sql(&mut s, q).rows,
            vec![vec![Cell::Int(22)], vec![Cell::Int(23)]],
            "{q}"
        );
    }
    assert_eq!(
        sql(
            &mut s,
            "SELECT __mors_window_0,ROW_NUMBER() OVER (ORDER BY id) FROM internal_names ORDER BY id"
        )
        .rows,
        vec![
            vec![Cell::Int(33), Cell::Int(1)],
            vec![Cell::Int(34), Cell::Int(2)]
        ]
    );
    for q in [
        "SELECT __mors_join_0 FROM (SELECT id FROM internal_names) d",
        "SELECT __mors_join_9 FROM internal_names",
        "SELECT __mors_join_0 FROM internal_names l JOIN internal_names r ON l.id=r.id",
        "SELECT __mors_window_1 FROM internal_names",
    ] {
        for prepare in [false, true] {
            assert!(s.execute(q, &[], prepare).is_err(), "{q}");
        }
    }
    sql(
        &mut s,
        "CREATE TABLE plain(id INT PRIMARY KEY, visible INT)",
    );
    sql(&mut s, "INSERT INTO plain VALUES (1,987),(2,654)");
    for q in [
        "SELECT id FROM plain ORDER BY __mors_join_0",
        "SELECT id FROM plain ORDER BY `__MORS_JOIN_0`",
        "SELECT id,ROW_NUMBER() OVER (ORDER BY __mors_join_0+1) FROM plain",
        "SELECT id,MAX(__mors_join_0) OVER (ORDER BY id) FROM plain",
        "SELECT MAX(id),ROW_NUMBER() OVER (ORDER BY __mors_agg_0) FROM plain",
        "SELECT __mors_window_0,ROW_NUMBER() OVER (ORDER BY id) FROM plain",
        "SELECT CONCAT_WS('x',__MORS_SF_0,id) FROM plain",
        "SELECT l.id FROM plain l WHERE EXISTS (SELECT 1 FROM plain r WHERE __mors_sf_0=r.visible)",
    ] {
        for prepare in [false, true] {
            let error = s.execute(q, &[], prepare).expect_err(q);
            assert_eq!((error.code, error.state), (20301, "HY000"), "{q}");
        }
    }
    sql(
        &mut s,
        "CREATE TABLE outside_names(id INT PRIMARY KEY, __mors_sf_0 INT)",
    );
    sql(&mut s, "INSERT INTO outside_names VALUES (1,987),(2,20)");
    assert_eq!(
        sql(&mut s, "SELECT n.id,(SELECT CONCAT_WS('x',__mors_sf_0,r.id) FROM plain r WHERE r.id=1) FROM outside_names n ORDER BY n.id").rows,
        vec![vec![Cell::Int(1), Cell::Text("987x1".into())],vec![Cell::Int(2),Cell::Text("20x1".into())]]
    );
    assert_eq!(
        sql(&mut s, "SELECT n.id FROM outside_names n WHERE EXISTS(SELECT 1 FROM plain r WHERE __mors_sf_0=r.visible)").rows,
        vec![vec![Cell::Int(1)]]
    );
    drop(s);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn unsupported_select_shape_never_opens_a_plan() {
    let engine = Engine::open(&test_path("unsupported-query")).unwrap();
    let mut session = engine.session();
    sql(&mut session, "CREATE TABLE w (grp INT)");
    sql(&mut session, "INSERT INTO w VALUES (1),(2)");
    sql(&mut session, "CREATE TABLE t1 (a INT)");
    sql(&mut session, "CREATE TABLE t2 (c INT)");
    crate::exec_guard::clear_physical_select_count();
    for statement in [
        "SELECT DISTINCT ON (grp) grp FROM w",
        "SELECT a FROM t1 GROUP BY a HAVING EXISTS(SELECT c FROM t2 GROUP BY c HAVING SUM(a)=c)",
    ] {
        let prepared = format!("PREPARE unsupported FROM '{statement}'");
        for (query, prepare) in [(statement, false), (statement, true), (&prepared, false)] {
            let error = session.execute(query, &[], prepare).unwrap_err();
            assert_eq!(error.code, 1235, "{query}");
            assert_eq!(error.state, "0A000", "{query}");
            assert_eq!(crate::exec_guard::physical_select_count(), 0, "{query}");
        }
    }
    assert_eq!(
        sql(&mut session, "SELECT 42").rows,
        vec![vec![Cell::Int(42)]]
    );
    assert_eq!(crate::exec_guard::physical_select_count(), 1);
}

#[test]
fn view_write_sources_locking_and_history_use_physical_select() {
    use crate::engine::TransactionIsolation;
    use crate::exec_guard::{clear_physical_select_count, physical_select_count};

    let path = test_path("write-lock-history-route");
    let engine = Engine::open_service(&path, TransactionIsolation::ReadCommitted, true).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    sql(&mut session, "CREATE TABLE src(id INT PRIMARY KEY, v INT)");
    sql(&mut session, "INSERT INTO src VALUES (1, 10)");
    sql(&mut session, "CREATE SNAPSHOT saved FOR TABLE default src");
    sql(&mut session, "UPDATE src SET v=20 WHERE id=1");

    clear_physical_select_count();
    sql(
        &mut session,
        "CREATE VIEW source_view AS SELECT id FROM src WHERE v=20",
    );
    assert_eq!(physical_select_count(), 0);

    for statement in [
        "CREATE TABLE materialized AS SELECT id FROM source_view",
        "INSERT INTO materialized SELECT id+1 FROM source_view",
    ] {
        clear_physical_select_count();
        sql(&mut session, statement);
        assert_eq!(physical_select_count(), 1, "{statement}");
    }
    assert_eq!(
        sql(&mut session, "SELECT id FROM materialized ORDER BY id").rows,
        [vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );

    for (statement, expected, executions) in [
        ("SELECT v FROM src {snapshot='saved'} WHERE id=1", 10, 1),
        ("SELECT v FROM src WHERE id=1 FOR UPDATE", 20, 1),
        // View candidates are captured and then rechecked under the row lock.
        ("SELECT id FROM source_view FOR UPDATE", 1, 2),
    ] {
        clear_physical_select_count();
        let described = session.execute(statement, &[], true).unwrap();
        assert!(described.rows.is_empty(), "{statement}");
        assert_eq!(physical_select_count(), 0, "{statement}");
        let executed = session.execute_prepared(statement, &[]).unwrap();
        assert_eq!(
            serde_json::to_value(executed.columns).unwrap(),
            serde_json::to_value(described.columns).unwrap(),
            "{statement}"
        );
        assert_eq!(executed.rows, [vec![Cell::Int(expected)]], "{statement}");
        assert_eq!(physical_select_count(), executions, "{statement}");
    }
    drop((session, engine));
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn derived_set_records_vector_execution_only_when_executed() {
    let engine = Engine::open(&test_path("derived-route")).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    sql(&mut session, "CREATE TABLE t (id INT PRIMARY KEY)");
    sql(&mut session, "INSERT INTO t VALUES (1)");
    let statement = "SELECT id FROM (SELECT id FROM t UNION ALL SELECT id FROM t) AS d";

    crate::exec_guard::clear_physical_select_count();
    let prepared = session.execute(statement, &[], true).unwrap();
    assert!(prepared.rows.is_empty());
    assert_eq!(crate::exec_guard::physical_select_count(), 0);
    let reply = sql(&mut session, statement);
    assert_eq!(reply.rows, vec![vec![Cell::Int(1)], vec![Cell::Int(1)]]);
    assert_eq!(crate::exec_guard::physical_select_count(), 1);
}

#[test]
fn w4_p1c3_q9_dual_route_on_synthetic_relations() {
    use crate::rocks::ReadableDatabase;
    use crate::storage::{
        View,
        column_layout::{SealBudget, try_auto_seal_table},
    };
    use std::sync::atomic::Ordering;

    let engine = Engine::open(&test_path("q9-both")).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    for ddl in [
        "CREATE TABLE part (p_partkey INT, p_name VARCHAR(55))",
        "CREATE TABLE supplier (s_suppkey INT, s_nationkey INT)",
        "CREATE TABLE lineitem (l_suppkey INT, l_partkey INT, l_orderkey INT, l_extendedprice DECIMAL(15,2), l_discount DECIMAL(15,2), l_quantity DECIMAL(15,2), id INT PRIMARY KEY)",
        "CREATE TABLE partsupp (ps_suppkey INT, ps_partkey INT, ps_supplycost DECIMAL(15,2))",
        "CREATE TABLE orders (o_orderkey INT PRIMARY KEY, o_orderdate DATE)",
        "CREATE TABLE nation (n_nationkey INT PRIMARY KEY, n_name VARCHAR(25))",
    ] {
        sql(&mut session, ddl);
    }
    let statement = "SELECT nation, o_year, SUM(amount) AS sum_profit FROM \
        (SELECT n_name AS nation, EXTRACT(YEAR FROM o_orderdate) AS o_year, \
         l_extendedprice * (1 - l_discount) - ps_supplycost * l_quantity AS amount \
         FROM part, supplier, lineitem, partsupp, orders, nation \
         WHERE s_suppkey = l_suppkey AND ps_suppkey = l_suppkey \
         AND ps_partkey = l_partkey AND p_partkey = l_partkey \
         AND o_orderkey = l_orderkey AND s_nationkey = n_nationkey \
         AND p_name LIKE '%pink%') AS profit \
         GROUP BY nation, o_year ORDER BY nation, o_year DESC";

    crate::exec_guard::clear_physical_select_count();
    let empty = sql(&mut session, statement);
    assert!(empty.rows.is_empty());
    assert_eq!(crate::exec_guard::physical_select_count(), 1);
    for insert in [
        "INSERT INTO part VALUES (1, 'hot pink'), (1, 'pink'), (2, 'black'), (3, NULL)",
        "INSERT INTO supplier VALUES (9, 4), (9, 4), (11, 99)",
        "INSERT INTO partsupp VALUES (9, 1, 3.00), (9, 2, 99.00), (9, 3, 99.00), (11, 1, 3.00)",
        "INSERT INTO lineitem VALUES (9, 1, 5, 20.00, 0.10, 2.00, 1), (9, 1, 5, 20.00, 0.10, 2.00, 2), (9, 1, 6, NULL, 0.10, 2.00, 3), (9, 2, 5, 20.00, 0.10, 2.00, 4), (9, NULL, 5, 20.00, 0.10, 2.00, 5), (9, 1, 99, 20.00, 0.10, 2.00, 6), (11, 1, 5, 20.00, 0.10, 2.00, 7)",
        "INSERT INTO orders VALUES (5, '2003-01-01'), (6, NULL)",
        "INSERT INTO nation VALUES (4, 'NZ')",
    ] {
        sql(&mut session, insert);
    }
    let db = engine.test_db();
    let line_schema = {
        let snapshot = db.begin_read().unwrap();
        let view = View::Read(&snapshot, 0, None);
        let _access = view.column_access();
        view.schema("default.lineitem").unwrap()
    };
    assert!(
        try_auto_seal_table(
            db,
            0,
            line_schema.id.unwrap(),
            &line_schema.primary,
            1,
            16 * 1024 * 1024,
            SealBudget {
                max_rows: 1,
                max_bytes: 16 * 1024 * 1024,
                max_blocks: 1
            },
        )
        .unwrap()
        .is_some()
    );

    let legacy = sql(&mut session, statement);
    assert_eq!(legacy.rows.len(), 2);
    assert_eq!(
        legacy.rows[0],
        [
            Cell::Text("NZ".into()),
            Cell::Int(2003),
            Cell::Decimal("96.0000".into())
        ]
    );
    assert_eq!(
        legacy.rows[1],
        [Cell::Text("NZ".into()), Cell::Null, Cell::Null]
    );
    let prepared = session.execute(statement, &[], true).unwrap();
    assert!(prepared.rows.is_empty());
    assert_eq!(
        serde_json::to_value(&prepared.columns).unwrap(),
        serde_json::to_value(&legacy.columns).unwrap()
    );

    crate::exec_guard::clear_physical_select_count();
    let parent = Budget::new(128 * 1024 * 1024);
    route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = Some(parent.clone()));
    let vector = sql(&mut session, statement);
    assert_eq!(crate::exec_guard::physical_select_count(), 1);
    assert_eq!(vector.rows, legacy.rows);
    assert_eq!(
        serde_json::to_value(vector.columns).unwrap(),
        serde_json::to_value(legacy.columns).unwrap()
    );
    assert!(parent.peak() > 0);
    assert_eq!(parent.used(), 0);

    // A synthetic legacy DATE can exist in stored rows although current
    // SQL assignment rejects it. Its YEAR error must remain unreachable
    // until both the order and nation join predicates match.
    {
        use crate::object_ids::{ColumnIdKind, reserve_column_ids};
        use crate::storage::{column_format, column_layout, column_mvcc};
        let snapshot = db.begin_read().unwrap();
        let view = View::Read(&snapshot, 0, None);
        let _access = view.column_access();
        let schema = view.schema("default.orders").unwrap();
        let row_id = *reserve_column_ids(db, ColumnIdKind::Row, 1)
            .unwrap()
            .start();
        let txn_id = *reserve_column_ids(db, ColumnIdKind::Transaction, 1)
            .unwrap()
            .start();
        let sort_key =
            column_format::sort_key_field(&schema.fields[0].kind, &Cell::Int(77)).unwrap();
        let publisher = column_mvcc::Publisher::open(db).unwrap();
        let outcome = publisher.publish(txn_id, None, None, |tx, seq| {
            column_layout::commit_row(
                tx,
                0,
                schema.id.unwrap(),
                schema.primary_id,
                seq,
                column_layout::RowMutation {
                    row_id,
                    expected: None,
                    sort_key,
                    row: Some(vec![Cell::Int(77), Cell::Date("0000-00-00".into())]),
                },
            )
        });
        assert!(matches!(outcome, column_mvcc::CommitOutcome::Committed(_)));
    }
    assert_eq!(sql(&mut session, statement).rows, legacy.rows);
    assert!(
        sql(&mut session, &statement.replace("%pink%", "%absent%"))
            .rows
            .is_empty()
    );
    sql(
        &mut session,
        "INSERT INTO lineitem VALUES (11, 1, 77, 20.00, 0.10, 2.00, 101)",
    );
    assert_eq!(sql(&mut session, statement).rows, legacy.rows);
    sql(&mut session, "DELETE FROM lineitem WHERE id = 101");
    sql(
        &mut session,
        "INSERT INTO lineitem VALUES (9, 1, 77, 20.00, 0.10, 2.00, 100)",
    );

    let expected = session.execute(statement, &[], false).unwrap_err();

    let actual = session.execute(statement, &[], false).unwrap_err();
    assert_eq!(
        (actual.code, actual.state, actual.message),
        (expected.code, expected.state, expected.message)
    );
    sql(&mut session, "DELETE FROM lineitem WHERE id = 100");
    assert_eq!(sql(&mut session, statement).rows, legacy.rows);

    let alternate = statement
        .replace("%pink%", "%hot%")
        .replace("1 - l_discount", "2 - l_discount");

    let alternate_legacy = sql(&mut session, &alternate);

    crate::exec_guard::clear_physical_select_count();
    assert_eq!(sql(&mut session, &alternate).rows, alternate_legacy.rows);
    assert_eq!(crate::exec_guard::physical_select_count(), 1);

    let subset = statement.replace("ps_partkey = l_partkey AND ", "");

    let subset_legacy = sql(&mut session, &subset);

    crate::exec_guard::clear_physical_select_count();
    assert_eq!(sql(&mut session, &subset).rows, subset_legacy.rows);
    assert_eq!(crate::exec_guard::physical_select_count(), 1);
    let cancel = session.cancel.clone();
    cancel.store(true, Ordering::Release);
    assert_eq!(
        session.execute(statement, &[], false).unwrap_err().code,
        1317
    );
    cancel.store(false, Ordering::Release);
    route::TEST_READ_HOOK.with(|slot| {
        let cancel = cancel.clone();
        *slot.borrow_mut() = Some(Box::new(move |_| cancel.store(true, Ordering::Release)));
    });
    crate::exec_guard::clear_physical_select_count();
    assert_eq!(
        session.execute(statement, &[], false).unwrap_err().code,
        1317
    );
    assert_eq!(crate::exec_guard::physical_select_count(), 1);
    assert_eq!(parent.used(), 0);
    route::TEST_READ_HOOK.with(|slot| *slot.borrow_mut() = None);
    cancel.store(false, Ordering::Release);
    if std::env::var_os("MORS_P1F_Q9_CHILD").is_some() {
        assert_eq!(super::scheduler::CpuPool::shared().active_for_test(), 0);
        assert_eq!(sql(&mut session, statement).rows, legacy.rows);
        assert_eq!(parent.used(), 0);
        println!("q9_cancel_1317_cpu_released=true sql_recovered=true");
    }
    route::TEST_READ_ERROR.set(true);
    crate::exec_guard::clear_physical_select_count();
    let error = session.execute(statement, &[], false).unwrap_err();
    assert_eq!(
        (error.code, error.message.as_str()),
        (1205, "injected scan I/O failure")
    );
    assert_eq!(crate::exec_guard::physical_select_count(), 1);
    assert_eq!(parent.used(), 0);
    route::TEST_READ_ERROR.set(false);

    let small = Budget::new(256);
    route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = Some(small.clone()));
    crate::exec_guard::clear_physical_select_count();
    assert_eq!(
        session.execute(statement, &[], false).unwrap_err().code,
        1037
    );
    assert_eq!(crate::exec_guard::physical_select_count(), 1);
    assert_eq!(small.used(), 0);
    route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = None);

    sql(&mut session, "CREATE ROLE profit_reader");
    sql(
        &mut session,
        "CREATE USER profit_user IDENTIFIED BY 'synthetic' DEFAULT ROLE profit_reader",
    );
    for table in ["part", "supplier", "lineitem", "partsupp", "orders"] {
        sql(
            &mut session,
            &format!("GRANT SELECT ON TABLE default.{table} TO profit_reader"),
        );
    }
    let identity = engine
        .internal_account_user("sys", "profit_user", None)
        .unwrap()
        .unwrap()
        .session;
    let mut reader = engine.session_for_user(identity).unwrap();
    crate::exec_guard::clear_physical_select_count();
    assert_eq!(
        reader.execute(statement, &[], false).unwrap_err().code,
        20101
    );
    assert_eq!(crate::exec_guard::physical_select_count(), 0);
    sql(
        &mut session,
        "GRANT SELECT ON TABLE default.nation TO profit_reader",
    );
    crate::exec_guard::clear_physical_select_count();
    assert_eq!(sql(&mut reader, statement).rows, legacy.rows);
    assert_eq!(crate::exec_guard::physical_select_count(), 1);
}

#[test]
fn w4_p1c3_prepare_comma_metadata_and_explain_sampling() {
    let engine = Engine::open(&test_path("prepare-comma")).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    for statement in [
        "CREATE TABLE a (id INT, av DECIMAL(15,2))",
        "CREATE TABLE b (id INT, bv VARCHAR(20))",
        "CREATE TABLE c (id INT, cv DATE)",
        "INSERT INTO a VALUES (1, 2.50)",
        "INSERT INTO b VALUES (1, 'x')",
        "INSERT INTO c VALUES (1, '2001-01-01')",
    ] {
        sql(&mut session, statement);
    }
    let query = "SELECT x.av AS amount, y.bv AS label, z.cv AS day FROM a x, b y, c z WHERE x.id=y.id AND y.id=z.id";
    let executed = sql(&mut session, query);
    let prepared = session.execute(query, &[], true).unwrap();
    assert_eq!(
        serde_json::to_value(prepared.columns).unwrap(),
        serde_json::to_value(executed.columns).unwrap()
    );
    assert!(
        session
            .execute(
                "SELECT id FROM a x, b y, c z WHERE x.id=y.id AND y.id=z.id",
                &[],
                true
            )
            .is_err()
    );
    let explain = session
        .execute(&format!("EXPLAIN {query}"), &[], false)
        .unwrap();
    assert_eq!(explain.columns[0].name, "TP QUERY PLAN");
    assert!(!explain.rows.is_empty());
}

#[test]
fn w4_p1c3_small_orders_avoid_detail_build_budget() {
    let engine = Engine::open(&test_path("small-orders")).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    for statement in [
        "CREATE TABLE part (p_partkey INT, p_name VARCHAR(55))",
        "CREATE TABLE supplier (s_suppkey INT, s_nationkey INT)",
        "CREATE TABLE lineitem (l_suppkey INT, l_partkey INT, l_orderkey INT, l_extendedprice DECIMAL(15,2), l_discount DECIMAL(15,2), l_quantity DECIMAL(15,2), id INT PRIMARY KEY)",
        "CREATE TABLE partsupp (ps_suppkey INT, ps_partkey INT, ps_supplycost DECIMAL(15,2))",
        "CREATE TABLE orders (o_orderkey INT PRIMARY KEY, o_orderdate DATE)",
        "CREATE TABLE nation (n_nationkey INT PRIMARY KEY, n_name VARCHAR(25))",
        "INSERT INTO part VALUES (1, 'pink')",
        "INSERT INTO supplier VALUES (9, 4)",
        "INSERT INTO partsupp VALUES (9, 1, 3.00)",
        "INSERT INTO orders VALUES (5, '2003-01-01')",
        "INSERT INTO nation VALUES (4, 'NZ')",
    ] {
        sql(&mut session, statement);
    }
    for start in (0..40_000).step_by(500) {
        let values = (start..start + 500)
            .map(|id| {
                format!(
                    "(9, 1, {}, 20.00, 0.10, 2.00, {id})",
                    if id == 0 { 5 } else { id + 100 }
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        sql(
            &mut session,
            &format!("INSERT INTO lineitem VALUES {values}"),
        );
    }
    let statement = "SELECT nation, o_year, SUM(amount) AS sum_profit FROM \
        (SELECT n_name AS nation, EXTRACT(YEAR FROM o_orderdate) AS o_year, \
         l_extendedprice * (1 - l_discount) - ps_supplycost * l_quantity AS amount \
         FROM part, supplier, lineitem, partsupp, orders, nation \
         WHERE s_suppkey = l_suppkey AND ps_suppkey = l_suppkey \
         AND ps_partkey = l_partkey AND p_partkey = l_partkey \
         AND o_orderkey = l_orderkey AND s_nationkey = n_nationkey \
         AND p_name LIKE '%pink%') AS profit \
         GROUP BY nation, o_year ORDER BY nation, o_year DESC";
    let metadata = session.execute(statement, &[], true).unwrap().columns;

    let parent = Budget::new(16 * 1024 * 1024);
    route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = Some(parent.clone()));
    let result = sql(&mut session, statement);
    assert_eq!(crate::exec_guard::physical_select_count(), 1);
    assert_eq!(
        result.rows,
        vec![vec![
            Cell::Text("NZ".into()),
            Cell::Int(2003),
            Cell::Decimal("12.0000".into())
        ]]
    );
    assert_eq!(
        serde_json::to_value(result.columns).unwrap(),
        serde_json::to_value(metadata).unwrap()
    );
    assert_eq!(parent.used(), 0);
    route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = None);
}

#[test]
fn w4_p1b3_shared_budget_limits_concurrent_sql_reads() {
    use crate::rocks::ReadableDatabase;
    use crate::storage::{
        View,
        column_layout::{SealBudget, try_auto_seal_table},
    };
    use std::sync::{Arc, Condvar, Mutex, atomic::Ordering};
    use std::time::Duration;
    let engine = Engine::open(&test_path("shared-budget")).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut setup = engine.session();
    sql(
        &mut setup,
        "CREATE TABLE sales (id INT PRIMARY KEY, amount DECIMAL(30,2), factor DECIMAL(10,2))",
    );
    sql(&mut setup, "INSERT INTO sales VALUES (1, 10, 2)");
    let db = engine.test_db();
    let snapshot = db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let access = view.column_access();
    let schema = view.schema("default.sales").unwrap();
    drop(access);
    drop(snapshot);
    assert!(
        try_auto_seal_table(
            db,
            0,
            schema.id.unwrap(),
            &schema.primary,
            1,
            16 * 1024 * 1024,
            SealBudget {
                max_rows: 1,
                max_bytes: 16 * 1024 * 1024,
                max_blocks: 1
            }
        )
        .unwrap()
        .is_some()
    );
    let parent = Budget::new(7 * 1024 * 1024);
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let first = engine.session();
    let first_cancel = first.cancel.clone();
    let second = engine.session();
    std::thread::scope(|scope| {
        for (id, mut session) in [(0, first), (1, second)] {
            let parent = parent.clone();
            let gate = gate.clone();
            let entered = entered_tx.clone();
            let done = done_tx.clone();
            scope.spawn(move || {
                route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = Some(parent));
                let once = std::cell::Cell::new(false);
                route::TEST_READ_HOOK.with(|slot| {
                    *slot.borrow_mut() = Some(Box::new(move |used| {
                        if used > 2 * 1024 * 1024 && !once.replace(true) {
                            entered.send(id).unwrap();
                            let (lock, ready) = &*gate;
                            let mut release = lock.lock().unwrap();
                            while !*release {
                                release = ready.wait(release).unwrap();
                            }
                        }
                    }))
                });
                let result = session.execute(
                    "SELECT SUM(amount * factor) FROM sales WHERE amount > 0",
                    &[],
                    false,
                );
                route::TEST_READ_HOOK.with(|slot| *slot.borrow_mut() = None);
                route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = None);
                done.send((id, result.map(|_| ()))).unwrap();
            });
        }
        let arrived_a = entered_rx.recv_timeout(Duration::from_secs(60));
        let arrived_b = entered_rx.recv_timeout(Duration::from_secs(60));
        let mut third = engine.session();

        route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = Some(parent.clone()));
        let rejected = third.execute(
            "SELECT SUM(amount * factor) FROM sales WHERE amount > 0",
            &[],
            false,
        );
        route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = None);

        let peak = parent.used();
        first_cancel.store(true, Ordering::Release);
        engine.cancel(&first_cancel);
        let (lock, ready) = &*gate;
        *lock.lock().unwrap() = true;
        ready.notify_all();
        let first_result = done_rx.recv_timeout(Duration::from_secs(60)).unwrap();
        let second_result = done_rx.recv_timeout(Duration::from_secs(60)).unwrap();
        assert!(
            arrived_a.is_ok() && arrived_b.is_ok(),
            "both SQL scans must reach cold read"
        );
        assert!(peak <= 7 * 1024 * 1024);
        assert_eq!(rejected.unwrap_err().code, 1037);
        for (id, result) in [first_result, second_result] {
            if id == 0 {
                assert_eq!(result.unwrap_err().code, 1317);
            } else {
                result.unwrap();
            }
        }
    });
    assert_eq!(parent.used(), 0);
}

#[test]
fn w4_sum_of_one_decimal_column_uses_vector_pipeline() {
    let engine = Engine::open(&test_path("sum-column")).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE sales (id INT PRIMARY KEY, amount DECIMAL(10,2), qty INT, eligible INT)",
    );
    sql(
        &mut session,
        "INSERT INTO sales VALUES (1, 10.50, 3, 1), (2, 20.25, 4, 1), (3, NULL, 5, 1), (4, 99.00, 6, 0)",
    );
    for statement in [
        "SELECT SUM(amount) FROM sales WHERE eligible > 0",
        "SELECT SUM((amount)) FROM sales WHERE eligible > 0",
        "SELECT SUM(amount) FROM sales WHERE eligible > 9",
    ] {
        let expected = sql(&mut session, statement).rows;

        crate::exec_guard::clear_physical_select_count();
        assert_eq!(sql(&mut session, statement).rows, expected, "{statement}");
        assert_eq!(crate::exec_guard::physical_select_count(), 1, "{statement}");

        crate::exec_guard::clear_physical_select_count();
        assert_eq!(sql(&mut session, statement).rows, expected, "{statement}");
        assert_eq!(crate::exec_guard::physical_select_count(), 1, "{statement}");
    }
    let integer = "SELECT SUM(qty) FROM sales WHERE eligible > 0";

    let integer_expected = sql(&mut session, integer).rows;

    crate::exec_guard::clear_physical_select_count();
    assert_eq!(sql(&mut session, integer).rows, integer_expected);
    assert_eq!(crate::exec_guard::physical_select_count(), 1);

    crate::exec_guard::clear_physical_select_count();
    assert_eq!(sql(&mut session, integer).rows, integer_expected);
    assert_eq!(crate::exec_guard::physical_select_count(), 1);
}

#[test]
fn w4_p1b3_variable_projection_is_not_a_column() {
    let engine = Engine::open(&test_path("variable-projection")).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE sales (id INT PRIMARY KEY, `@amount` DECIMAL(10,0), factor DECIMAL(10,0), eligible INT)",
    );
    sql(&mut session, "INSERT INTO sales VALUES (1, 40, 2, 1)");
    sql(&mut session, "SET @amount = 1");
    for expr in ["@amount * factor", "factor * @amount"] {
        let statement = format!("SELECT SUM({expr}) FROM sales WHERE eligible > 0");

        let expected = sql(&mut session, &statement).rows;
        assert_eq!(expected, vec![vec![Cell::Float(2.0)]]);

        crate::exec_guard::clear_physical_select_count();
        assert_eq!(sql(&mut session, &statement).rows, expected);
        assert_eq!(crate::exec_guard::physical_select_count(), 1);
    }

    for expr in ["`@amount` * factor", "factor * `@amount`"] {
        crate::exec_guard::clear_physical_select_count();
        let statement = format!("SELECT SUM({expr}) FROM sales WHERE eligible > 0");
        assert_eq!(
            sql(&mut session, &statement).rows,
            vec![vec![Cell::Decimal("80".into())]]
        );
        assert_eq!(crate::exec_guard::physical_select_count(), 1);
    }
}

#[test]
fn w4_p1b3_primary_prefix_keeps_lookup() {
    let engine = Engine::open(&test_path("primary-prefix")).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE sales (k INT, id INT, amount DECIMAL(10,2), factor DECIMAL(4,2), PRIMARY KEY(k,id))",
    );
    sql(
        &mut session,
        "INSERT INTO sales VALUES (7, 1, 10, 0.25), (8, 2, 40, 0.25)",
    );
    let statement = "SELECT SUM(amount * factor) FROM sales WHERE k = 7";

    crate::exec_guard::clear_physical_select_count();
    crate::query::PRIMARY_PREFIX_LOOKUPS.set(0);
    assert_eq!(
        sql(&mut session, statement).rows,
        vec![vec![Cell::Decimal("2.5000".into())]]
    );
    assert_eq!(crate::exec_guard::physical_select_count(), 1);
    assert!(crate::query::PRIMARY_PREFIX_LOOKUPS.get() > 0);

    crate::exec_guard::clear_physical_select_count();
    assert_eq!(
        sql(&mut session, statement).rows,
        vec![vec![Cell::Decimal("2.5000".into())]]
    );
    assert_eq!(crate::exec_guard::physical_select_count(), 1);
}

#[test]
fn w4_p1b3_wide_scale_predicate_uses_exact_comparison() {
    let engine = Engine::open(&test_path("wide-scale")).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE sales (id INT PRIMARY KEY, amount DECIMAL(10,2), factor DECIMAL(4,2), quantity DECIMAL(15,2))",
    );
    sql(
        &mut session,
        "INSERT INTO sales VALUES (1, 10, 0.25, 1), (2, 20, 0.25, 0)",
    );
    let statement = "SELECT SUM(amount * factor) FROM sales WHERE quantity > 0.0000000000000000000000000000000000001";

    let expected = sql(&mut session, statement).rows;
    assert_eq!(expected, vec![vec![Cell::Decimal("2.5000".into())]]);

    crate::exec_guard::clear_physical_select_count();
    assert_eq!(sql(&mut session, statement).rows, expected);
    assert_eq!(crate::exec_guard::physical_select_count(), 1);
}

#[test]
fn w4_p1b3_same_view_and_authorization() {
    let engine = Engine::open(&test_path("views")).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut writer = engine.session();
    sql(
        &mut writer,
        "CREATE TABLE sales (id INT PRIMARY KEY, amount DECIMAL(10,2), discount DECIMAL(4,2), eligible INT)",
    );
    sql(&mut writer, "INSERT INTO sales VALUES (1, 10, 0.25, 1)");
    sql(
        &mut writer,
        "CREATE SNAPSHOT initial FOR TABLE default sales",
    );
    sql(&mut writer, "CREATE ROLE restricted");
    sql(
        &mut writer,
        "CREATE USER denied IDENTIFIED BY 'synthetic' DEFAULT ROLE restricted",
    );
    let identity = engine
        .internal_account_user("sys", "denied", None)
        .unwrap()
        .unwrap()
        .session;
    let mut denied = engine.session_for_user(identity).unwrap();

    let mut rr = engine.session();
    let mut rc = engine.session();
    let statement = "SELECT SUM(amount * discount) FROM sales WHERE eligible > 0";

    sql(
        &mut rr,
        "SET SESSION transaction_isolation='REPEATABLE-READ'",
    );
    sql(
        &mut rc,
        "SET SESSION transaction_isolation='READ-COMMITTED'",
    );
    sql(&mut rr, "BEGIN");
    sql(&mut rc, "BEGIN");
    let read = |session: &mut Session, expected| {
        crate::exec_guard::clear_physical_select_count();
        assert_eq!(
            sql(session, statement).rows,
            vec![vec![Cell::Decimal(expected)]]
        );
        assert_eq!(crate::exec_guard::physical_select_count(), 1);
    };
    read(&mut rr, "2.5000".into());
    read(&mut rc, "2.5000".into());

    sql(&mut writer, "INSERT INTO sales VALUES (2, 20, 0.25, 1)");
    read(&mut rr, "2.5000".into());
    read(&mut rc, "7.5000".into());

    sql(
        &mut writer,
        "SET SESSION transaction_isolation='READ-COMMITTED'",
    );
    sql(&mut writer, "BEGIN");
    sql(&mut writer, "INSERT INTO sales VALUES (3, 40, 0.25, 1)");
    read(&mut writer, "17.5000".into());
    read(&mut rc, "7.5000".into());
    sql(&mut writer, "ROLLBACK");
    sql(&mut rr, "ROLLBACK");
    sql(&mut rc, "ROLLBACK");

    crate::exec_guard::clear_physical_select_count();
    assert_eq!(
        sql(
            &mut writer,
            "SELECT SUM(amount * discount) FROM sales {snapshot='initial'} WHERE eligible > 0",
        )
        .rows,
        vec![vec![Cell::Decimal("2.5000".into())]]
    );
    assert_eq!(crate::exec_guard::physical_select_count(), 1);

    let peers = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| {
                let mut session = engine.session();

                peers.wait();
                read(&mut session, "7.5000".into());
            });
        }
    });

    crate::exec_guard::clear_physical_select_count();
    assert_eq!(
        denied.execute(statement, &[], false).unwrap_err().code,
        20101
    );
    assert_eq!(crate::exec_guard::physical_select_count(), 0);

    sql(
        &mut writer,
        "PREPARE product_sum FROM 'SELECT SUM(amount * discount) FROM sales WHERE eligible > ?'",
    );
    sql(&mut writer, "SET @minimum = 0");
    crate::exec_guard::clear_physical_select_count();
    assert_eq!(
        sql(&mut writer, "EXECUTE product_sum USING @minimum").rows,
        vec![vec![Cell::Decimal("7.5000".into())]]
    );
    assert_eq!(crate::exec_guard::physical_select_count(), 1);
}

#[test]
fn decimal_sum_algorithms_agree_on_overflow_precedence() {
    let engine = Engine::open(&test_path("first-error")).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE sales (id INT PRIMARY KEY, amount DECIMAL(38,0), multiplier DECIMAL(1,0), eligible INT)",
    );
    let almost_max = "90000000000000000000000000000000000000";
    sql(
        &mut session,
        &format!(
            "INSERT INTO sales VALUES (1, {almost_max}, 1, 1), (2, {almost_max}, 1, 1), (3, {almost_max}, 3, 1)"
        ),
    );
    let statement = "SELECT SUM(amount * multiplier) FROM sales WHERE eligible > 0";
    let error = |session: &mut Session, disable_specialization, statement: &str| {
        route::TEST_DISABLE_DECIMAL_SPECIALIZATION.set(disable_specialization);

        crate::exec_guard::clear_physical_select_count();
        let err = session.execute(statement, &[], false).unwrap_err();
        route::TEST_DISABLE_DECIMAL_SPECIALIZATION.set(false);
        assert_eq!(crate::exec_guard::physical_select_count(), 1);
        (err.code, err.state, err.message)
    };
    let sum_general = error(&mut session, true, statement);
    let sum_specialized = error(&mut session, false, statement);
    assert_eq!(sum_general, sum_specialized);
    sql(&mut session, "DELETE FROM sales WHERE id = 2");
    let product_general = error(&mut session, true, statement);
    let product_specialized = error(&mut session, false, statement);
    assert_eq!(product_general, product_specialized);
    assert_ne!(product_general, sum_general);
}

#[test]
fn s3a_point_and_secondary_index_lookups_bypass_full_scans() {
    let engine = Engine::open(&test_path("auto-index-bypass")).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE sbtest_rt (id INT PRIMARY KEY, k INT, c CHAR(32), INDEX idx_c (c))",
    );
    sql(
        &mut session,
        "INSERT INTO sbtest_rt VALUES (1, 10, 'alpha'), (2, 20, 'beta')",
    );
    for query in [
        "SELECT k FROM sbtest_rt WHERE id = 2",
        "SELECT id, k FROM sbtest_rt WHERE c = 'alpha'",
    ] {
        crate::exec_guard::clear_physical_select_count();
        let auto_reply = sql(&mut session, query);
        assert_eq!(crate::exec_guard::physical_select_count(), 1);

        crate::exec_guard::clear_physical_select_count();
        let vector_reply = sql(&mut session, query);
        assert_eq!(crate::exec_guard::physical_select_count(), 1);
        assert_eq!(auto_reply.rows, vector_reply.rows);
    }
}

#[test]
fn p1_uncommitted_tx_read_your_writes_savepoint_and_rollback_use_vector() {
    let engine = Engine::open(&test_path("p1-tx-ryw")).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE tx_ryw (id INT PRIMARY KEY, val VARCHAR(32))",
    );
    sql(
        &mut session,
        "INSERT INTO tx_ryw VALUES (1, 'init'), (2, 'keep')",
    );

    sql(&mut session, "BEGIN");
    sql(&mut session, "INSERT INTO tx_ryw VALUES (3, 'inserted')");
    sql(&mut session, "SAVEPOINT sp1");
    sql(
        &mut session,
        "UPDATE tx_ryw SET val = 'updated' WHERE id = 2",
    );
    sql(&mut session, "DELETE FROM tx_ryw WHERE id = 1");

    crate::exec_guard::clear_physical_select_count();
    let after_dml = sql(&mut session, "SELECT id, val FROM tx_ryw ORDER BY id");
    assert_eq!(crate::exec_guard::physical_select_count(), 1);
    assert_eq!(
        after_dml.rows,
        vec![
            vec![Cell::Int(2), Cell::Text("updated".into())],
            vec![Cell::Int(3), Cell::Text("inserted".into())],
        ]
    );

    sql(&mut session, "ROLLBACK TO sp1");
    crate::exec_guard::clear_physical_select_count();
    let after_sp = sql(&mut session, "SELECT id, val FROM tx_ryw ORDER BY id");
    assert_eq!(crate::exec_guard::physical_select_count(), 1);
    assert_eq!(
        after_sp.rows,
        vec![
            vec![Cell::Int(1), Cell::Text("init".into())],
            vec![Cell::Int(2), Cell::Text("keep".into())],
            vec![Cell::Int(3), Cell::Text("inserted".into())],
        ]
    );

    sql(&mut session, "ROLLBACK");
    crate::exec_guard::clear_physical_select_count();
    let after_rb = sql(&mut session, "SELECT id, val FROM tx_ryw ORDER BY id");
    assert_eq!(crate::exec_guard::physical_select_count(), 1);
    assert_eq!(
        after_rb.rows,
        vec![
            vec![Cell::Int(1), Cell::Text("init".into())],
            vec![Cell::Int(2), Cell::Text("keep".into())],
        ]
    );
}

#[test]
fn p1_index_lookups_pk_prefix_and_secondary_stay_in_vector_without_full_scan() {
    let engine = Engine::open(&test_path("p1-index-lookups")).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE idx_t (k1 INT, k2 INT, tag VARCHAR(32), v INT, PRIMARY KEY (k1, k2), INDEX idx_tag (tag))",
    );
    sql(
        &mut session,
        "INSERT INTO idx_t VALUES (1, 10, 'alpha', 100), (1, 20, 'beta', 200), (2, 10, 'alpha', 300)",
    );

    for (query, expect_pk, expect_sec) in [
        ("SELECT v FROM idx_t WHERE k1 = 1 AND k2 = 20", true, false),
        (
            "SELECT k2, v FROM idx_t WHERE k1 = 1 AND v >= 100 ORDER BY k2 LIMIT 1",
            true,
            false,
        ),
        (
            "SELECT k1, k2 FROM idx_t WHERE tag = 'alpha' AND v > 150",
            false,
            true,
        ),
    ] {
        let legacy = sql(&mut session, query);

        crate::exec_guard::clear_physical_select_count();
        crate::query::PRIMARY_PREFIX_LOOKUPS.set(0);
        let base_sec = crate::exec_guard::snapshot_stats().secondary_index_lookups;
        let auto = sql(&mut session, query);

        assert_eq!(crate::exec_guard::physical_select_count(), 1, "{query}");
        assert_eq!(auto.rows, legacy.rows, "{query}");
        if expect_pk {
            assert!(crate::query::PRIMARY_PREFIX_LOOKUPS.get() > 0, "{query}");
        }
        if expect_sec {
            assert!(
                crate::exec_guard::snapshot_stats().secondary_index_lookups > base_sec,
                "{query}"
            );
        }
    }
}

#[test]
fn p1_scalar_fallback_string_date_json_vector_metadata_and_values_parity() {
    let engine = Engine::open(&test_path("p1-scalar-fallback")).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE sf_t (id INT PRIMARY KEY, s VARCHAR(32), d DATE, j JSON, v VECF32(3))",
    );
    sql(
        &mut session,
        "INSERT INTO sf_t VALUES (1, 'hello', '2025-01-10', '{\"a\": 42}', '[1, 0, 0]'), (2, 'world', '2025-02-20', '{\"a\": 7}', '[0, 1, 0]')",
    );

    let query = "SELECT UPPER(s) AS u, DATE_ADD(d, INTERVAL 1 DAY) AS next_d, JSON_EXTRACT(j, '$.a') AS ja, COSINE_DISTANCE(v, '[1,0,0]') AS dist FROM sf_t WHERE CHAR_LENGTH(s) = 5 AND JSON_EXTRACT(j, '$.a') > 10 ORDER BY id";

    let legacy = sql(&mut session, query);

    crate::exec_guard::clear_physical_select_count();
    let auto = sql(&mut session, query);

    assert_eq!(crate::exec_guard::physical_select_count(), 1);
    assert_eq!(auto.rows, legacy.rows);
    assert_eq!(
        auto.columns
            .iter()
            .map(|c| (&c.name, &c.kind, c.length, c.scale))
            .collect::<Vec<_>>(),
        legacy
            .columns
            .iter()
            .map(|c| (&c.name, &c.kind, c.length, c.scale))
            .collect::<Vec<_>>()
    );
}

#[test]
fn p1_temp_table_and_system_table_visibility_use_vector() {
    let engine = Engine::open(&test_path("p1-temp-sys")).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE shadow_t (id INT PRIMARY KEY, val VARCHAR(20))",
    );
    sql(&mut session, "INSERT INTO shadow_t VALUES (1, 'perm')");
    sql(
        &mut session,
        "CREATE TEMPORARY TABLE shadow_t (id INT PRIMARY KEY, val VARCHAR(20))",
    );
    sql(&mut session, "INSERT INTO shadow_t VALUES (1, 'temp')");

    crate::exec_guard::clear_physical_select_count();
    let tmp_res = sql(&mut session, "SELECT id, val FROM shadow_t WHERE id = 1");
    assert_eq!(crate::exec_guard::physical_select_count(), 1);
    assert_eq!(
        tmp_res.rows,
        vec![vec![Cell::Int(1), Cell::Text("temp".into())]]
    );

    crate::exec_guard::clear_physical_select_count();
    let sys_res = sql(
        &mut session,
        "SELECT relname FROM mo_catalog.mo_tables WHERE relname = 'shadow_t' ORDER BY relname",
    );
    assert_eq!(crate::exec_guard::physical_select_count(), 1);
    assert_eq!(sys_res.rows, vec![vec![Cell::Text("shadow_t".into())]]);

    // Non-sys tenant cannot see mo_catalog.mo_account.
    sql(
        &mut session,
        "CREATE ACCOUNT tenant_vis ADMIN_NAME 'adm' IDENTIFIED BY 'secret'",
    );
    let tenant = engine
        .internal_account_admin("tenant_vis", "adm")
        .unwrap()
        .unwrap()
        .tenant;
    let mut tenant_sess = engine.session_for_tenant(tenant).unwrap();
    let err = tenant_sess
        .execute("SELECT * FROM mo_catalog.mo_account", &[], false)
        .unwrap_err();
    assert_eq!(err.code, 1064);
}

#[test]
fn p3a_all_join_variants_execute_one_physical_plan() {
    let engine = Engine::open(&test_path("p3a-join-variants")).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE ja (id INT PRIMARY KEY, k INT, v INT)",
    );
    sql(
        &mut session,
        "CREATE TABLE jb (id INT PRIMARY KEY, k INT, w INT)",
    );
    sql(
        &mut session,
        "CREATE TABLE jc (id INT PRIMARY KEY, k INT, z INT)",
    );
    sql(
        &mut session,
        "INSERT INTO ja VALUES (1, 10, 100), (2, 20, 200)",
    );
    sql(
        &mut session,
        "INSERT INTO jb VALUES (2, 20, 2000), (3, 30, 3000)",
    );
    sql(
        &mut session,
        "INSERT INTO jc VALUES (2, 20, 20000), (4, 40, 40000)",
    );

    for stmt in [
        "SELECT ja.id, jb.id FROM ja INNER JOIN jb ON ja.k = jb.k",
        "SELECT ja.id, jb.id FROM ja LEFT JOIN jb ON ja.k = jb.k",
        "SELECT ja.id, jb.id FROM ja RIGHT JOIN jb ON ja.k = jb.k",
        "SELECT ja.id, jb.id FROM ja FULL JOIN jb ON ja.k = jb.k",
        "SELECT ja.id, jb.id FROM ja CROSS JOIN jb",
        "SELECT id, k, v, w FROM ja JOIN jb USING (id, k)",
        "SELECT id, k, v, w FROM ja NATURAL JOIN jb",
        "SELECT ja.id, jb.id, jc.id FROM ja JOIN (jb LEFT JOIN jc ON jb.k = jc.k) ON ja.k = jb.k",
        "SELECT ja.id, jb.id FROM ja JOIN jb ON ja.k < jb.k",
        "SELECT t1.id FROM ja t1 JOIN ja t2 ON t1.k = t2.k JOIN ja t3 ON t2.k = t3.k JOIN ja t4 ON t3.k = t4.k JOIN ja t5 ON t4.k = t5.k JOIN ja t6 ON t5.k = t6.k JOIN ja t7 ON t6.k = t7.k JOIN ja t8 ON t7.k = t8.k JOIN ja t9 ON t8.k = t9.k JOIN ja t10 ON t9.k = t10.k",
    ] {
        crate::exec_guard::clear_physical_select_count();
        let reply = sql(&mut session, stmt);
        assert_eq!(crate::exec_guard::physical_select_count(), 1, "{stmt}");
        assert!(!reply.rows.is_empty(), "{stmt}");
    }
}

#[test]
fn derived_join_sink_stops_before_later_projection_error() {
    let path = test_path("join-sink-stop");
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    sql(&mut session, "CREATE TABLE vals(k INT)");
    sql(
        &mut session,
        "INSERT INTO vals SELECT result FROM generate_series(1,10000) g",
    );
    sql(&mut session, "CREATE TABLE one_row(k INT)");
    sql(&mut session, "INSERT INTO one_row VALUES(1)");
    let query =
        "SELECT x FROM (SELECT a.k+9223372036854770807 AS x FROM vals a CROSS JOIN one_row b) d";
    let parent = Budget::new(128 * 1024 * 1024);
    route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = Some(parent.clone()));
    assert_eq!(session.execute(query, &[], false).unwrap_err().code, 1264);
    assert_eq!(parent.used(), 0);
    assert_eq!(
        sql(&mut session, &format!("{query} LIMIT 1")).rows,
        [[Cell::Int(9223372036854770808)]]
    );
    assert!(parent.peak() > 0);
    assert_eq!(parent.used(), 0);
    route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = None);
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn derived_topk_probes_only_when_executed() {
    use crate::ivfflat::DECODED_ENTRIES;

    let path = test_path("ivfflat-derived");
    let engine = Engine::open(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    for statement in [
        "CREATE TABLE vectors(id INT PRIMARY KEY, embedding VECF32(2), KEY vec USING ivfflat(embedding) LISTS=1)",
        "INSERT INTO vectors VALUES (1,'[3,4]'),(2,'[0,0]'),(3,NULL)",
    ] {
        session.execute(statement, &[], false).unwrap();
    }

    for (query, expected, uses_index) in [
        (
            "SELECT * FROM (SELECT id FROM vectors ORDER BY l2_distance(embedding,'[0,0]') LIMIT 1) d",
            2,
            true,
        ),
        (
            "SELECT * FROM (SELECT id FROM vectors ORDER BY round(l2_distance(embedding,'[0,0]'),2) LIMIT 1) d",
            3,
            false,
        ),
        (
            "SELECT * FROM (SELECT id FROM vectors ORDER BY id LIMIT 1) d",
            1,
            false,
        ),
        (
            "SELECT * FROM (SELECT id FROM vectors WHERE id=3) d",
            3,
            false,
        ),
    ] {
        DECODED_ENTRIES.set(0);
        let prepared = session.execute(query, &[], true).unwrap();
        assert!(prepared.rows.is_empty());
        assert_eq!(DECODED_ENTRIES.get(), 0, "{query}");
        assert_eq!(
            session.execute(query, &[], false).unwrap().rows,
            vec![vec![Cell::Int(expected)]],
            "{query}"
        );
        assert_eq!(DECODED_ENTRIES.get() > 0, uses_index, "{query}");
    }

    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn rank_modes_reach_only_their_scans_and_never_share_different_candidates() {
    use crate::ivfflat::DECODED_ENTRIES;
    let path = test_path("ivfflat-scoped-rank");
    let engine = Engine::open(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE vr(id INT PRIMARY KEY, embedding VECF32(1))",
    );
    let rows = (1..=240)
        .map(|n| format!("({n},'[{n}]')"))
        .collect::<Vec<_>>()
        .join(",");
    sql(&mut session, &format!("INSERT INTO vr VALUES {rows}"));
    sql(
        &mut session,
        "CREATE INDEX v_idx USING ivfflat ON vr(embedding) LISTS=8",
    );
    sql(&mut session, "SET probe_limit=8");
    let base = "SELECT id FROM vr WHERE id>100 AND embedding IS NOT NULL ORDER BY l2_distance(embedding,'[0]') LIMIT 5 BY RANK WITH OPTION ";
    let post = format!("{base}'mode=post'");
    let force = format!("{base}'mode=force'");
    let expected = (101..=105)
        .map(|id| vec![Cell::Int(id)])
        .collect::<Vec<_>>();
    let mut run = |query: &str, rows: &[Vec<Cell>]| {
        DECODED_ENTRIES.set(0);
        let prepared = session.execute(query, &[], true).unwrap();
        assert!(prepared.rows.is_empty());
        assert_eq!(
            DECODED_ENTRIES.get(),
            0,
            "prepare read an index for {query}"
        );
        let reply = sql(&mut session, query);
        assert_eq!(
            serde_json::to_value(&reply.columns).unwrap(),
            serde_json::to_value(&prepared.columns).unwrap(),
            "{query}"
        );
        assert_eq!(reply.rows, rows, "{query}");
        DECODED_ENTRIES.get()
    };
    let decoded = run(&post, &[]);
    assert!(decoded > 0);
    assert_eq!(run(&force, &expected), 0);
    for (a, b) in [(&post, &force), (&force, &post)] {
        for query in [
            format!("({a}) UNION ALL ({b}) ORDER BY id"),
            format!(
                "WITH a AS ({a}), b AS ({b}) SELECT * FROM a UNION ALL SELECT * FROM b ORDER BY id"
            ),
            format!("SELECT * FROM ({a}) a UNION ALL SELECT * FROM ({b}) b ORDER BY id"),
        ] {
            assert_eq!(run(&query, &expected), decoded, "{query}");
        }
    }
    let outer = "WITH q AS (SELECT id,l2_distance(embedding,'[0]') AS d FROM vr WHERE id>100) SELECT id FROM q ORDER BY d LIMIT 5 BY RANK WITH OPTION 'mode=post'";
    assert_eq!(run(outer, &expected), 0);
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn fulltext_prepare_describes_without_running_the_physical_plan() {
    use crate::exec_guard::{clear_physical_select_count, physical_select_count};

    let engine = Engine::open(&test_path("fulltext-prepare")).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE ft(id INT PRIMARY KEY, body TEXT, FULLTEXT(body))",
    );
    sql(&mut session, "INSERT INTO ft VALUES (1,'one'),(2,NULL)");
    let query = "SELECT MATCH(body) AGAINST('one') AS score FROM ft";
    sql(&mut session, &format!("CREATE VIEW scored AS {query}"));

    for (query, count) in [(query, 1), ("SELECT score FROM scored", 2)] {
        clear_physical_select_count();
        let described = session.execute(query, &[], true).unwrap();
        assert_eq!(described.columns[0].kind, "float32");
        assert_eq!(physical_select_count(), 0);
        sql(
            &mut session,
            &format!("PREPARE fulltext_stmt FROM '{}'", query.replace('\'', "''")),
        );
        assert_eq!(physical_select_count(), 0);
        for reply in [
            sql(&mut session, "EXECUTE fulltext_stmt"),
            session.execute_prepared(query, &[]).unwrap(),
            sql(&mut session, query),
        ] {
            assert_eq!(reply.rows.len(), count);
            assert_eq!(reply.columns[0].kind, "float32");
        }
        assert_eq!(physical_select_count(), 3);
        sql(&mut session, "DEALLOCATE PREPARE fulltext_stmt");
    }
}

#[test]
fn fulltext_distinct_releases_budget_and_view_checks_source_privileges() {
    use std::sync::atomic::Ordering;

    let engine = Engine::open(&test_path("fulltext-route")).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    for statement in [
        "CREATE TABLE ft(id INT PRIMARY KEY, body TEXT, FULLTEXT(body))",
        "INSERT INTO ft VALUES (1,'one'),(2,'one one'),(3,NULL),(4,'two')",
        "SET view_security_type='DEFINER'",
        "CREATE VIEW scored AS SELECT id,MATCH(body) AGAINST('one') AS score FROM ft",
        "SET view_security_type='INVOKER'",
        "CREATE VIEW invoker_scored AS SELECT id,MATCH(body) AGAINST('one') AS score FROM ft",
        "CREATE ROLE ft_reader",
        "CREATE USER ft_user IDENTIFIED BY 'synthetic' DEFAULT ROLE ft_reader",
        "GRANT SELECT ON TABLE default.scored TO ft_reader",
        "GRANT SELECT ON TABLE default.invoker_scored TO ft_reader",
    ] {
        sql(&mut session, statement);
    }
    let identity = engine
        .internal_account_user("sys", "ft_user", None)
        .unwrap()
        .unwrap()
        .session;
    let mut reader = engine.session_for_user(identity).unwrap();
    assert_eq!(
        sql(
            &mut reader,
            "SELECT id FROM scored WHERE score IS NULL ORDER BY id"
        )
        .rows,
        [vec![Cell::Int(3)], vec![Cell::Int(4)]]
    );
    let invoker = "SELECT id FROM invoker_scored WHERE score IS NULL ORDER BY id";
    assert_eq!(reader.execute(invoker, &[], false).unwrap_err().code, 20101);
    sql(
        &mut session,
        "GRANT SELECT ON TABLE default.ft TO ft_reader",
    );
    assert_eq!(
        sql(&mut reader, invoker).rows,
        [vec![Cell::Int(3)], vec![Cell::Int(4)]]
    );

    let query = "SELECT DISTINCT id FROM ft WHERE MATCH(body) AGAINST('one') LIMIT 1";
    let parent = Budget::new(16 * 1024 * 1024);
    route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = Some(parent.clone()));
    let cancel = session.cancel.clone();
    route::TEST_READ_HOOK.with(|slot| {
        let cancel = cancel.clone();
        *slot.borrow_mut() = Some(Box::new(move |_| cancel.store(true, Ordering::Release)));
    });
    assert_eq!(session.execute(query, &[], false).unwrap_err().code, 1317);
    assert_eq!(parent.used(), 0);
    route::TEST_READ_HOOK.with(|slot| *slot.borrow_mut() = None);
    cancel.store(false, Ordering::Release);

    let small = Budget::new(256);
    route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = Some(small.clone()));
    assert_eq!(session.execute(query, &[], false).unwrap_err().code, 1037);
    assert_eq!(small.used(), 0);
    route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = None);
    assert_eq!(sql(&mut session, query).rows, [vec![Cell::Int(2)]]);
}

#[test]
fn extreme_cosine_ranking() {
    use crate::ivfflat::DECODED_ENTRIES;
    let path = test_path("cosine-rank");
    let engine = Engine::open(&path).unwrap();
    let mut s = engine.session();
    for (width, x) in [
        (32, "1e20"),
        (32, "1e-30"),
        (64, "1e200"),
        (64, "1e-200"),
        (32, "1"),
        (64, "1"),
    ] {
        sql(
            &mut s,
            &format!(
                "create table v(id int primary key, a vecf{width}(2) not null, key vi using ivfflat(a) lists=1 op_type 'vector_cosine_ops')"
            ),
        );
        sql(
            &mut s,
            &format!("insert into v values (1,'[1,1]'),(2,'[{x},0]')"),
        );
        for (suffix, entries) in [("", 2), (" by rank with option 'mode=force'", 0)] {
            let q = format!(
                "select id,cosine_distance(a,'[1,0]') as d from v order by d limit 1{suffix}"
            );
            DECODED_ENTRIES.set(0);
            let rows = sql(&mut s, &q).rows;
            assert_eq!(DECODED_ENTRIES.get(), entries, "{q}");
            assert_eq!(rows, vec![vec![Cell::Int(2), Cell::Float(0.0)]], "{x}");
        }
        sql(&mut s, "drop table v");
    }
    drop(s);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn extreme_cosine_trained_writes() {
    use crate::ivfflat::DECODED_ENTRIES;
    let path = test_path("cosine-write");
    let engine = Engine::open(&path).unwrap();
    let mut s = engine.session();
    for (width, huge, tiny, offset) in [
        (32, "3e38", "1e-30", "1e38"),
        (64, "1e308", "1e-200", "3e307"),
    ] {
        sql(
            &mut s,
            &format!("create table v(id int primary key, a vecf{width}(2))"),
        );
        sql(
            &mut s,
            &format!(
                "insert into v values (1,'[{huge},0]'),(2,'[{huge},0]'),(3,'[0,{tiny}]'),(4,NULL)"
            ),
        );
        sql(
            &mut s,
            "create index vi using ivfflat on v(a) lists=2 op_type 'vector_cosine_ops'",
        );
        sql(&mut s, "set probe_limit=1");
        let query = format!(
            "select id from v where cosine_distance(a,'[0,{huge}]') < 0.1 order by cosine_distance(a,'[0,{huge}]') limit 4"
        );
        for (statement, ids) in [
            ("begin".to_string(), vec![3]),
            (
                format!("update v set a='[{offset},{huge}]' where id=1"),
                vec![3, 1],
            ),
            ("insert into v values(5,'[1,4]')".to_string(), vec![3, 5, 1]),
            ("rollback".to_string(), vec![3]),
        ] {
            sql(&mut s, &statement);
            DECODED_ENTRIES.set(0);
            let rows = sql(&mut s, &query).rows;
            assert_eq!(DECODED_ENTRIES.get(), ids.len(), "{statement}");
            assert_eq!(
                rows,
                ids.into_iter()
                    .map(|id| vec![Cell::Int(id)])
                    .collect::<Vec<_>>()
            );
        }
        sql(&mut s, "drop table v");
    }
    drop(s);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn extreme_cosine_checks_access_before_probing() {
    use crate::ivfflat::DECODED_ENTRIES;
    let path = test_path("cosine-access");
    let engine = Engine::open(&path).unwrap();
    let mut admin = engine.session();
    for statement in [
        "create table v(id int primary key, a vecf64(2) not null, key vi using ivfflat(a) lists=1 op_type 'vector_cosine_ops')",
        "insert into v values (1,'[1,1]'),(2,'[1e200,0]')",
        "create role v_reader",
        "create user v_user identified by 'synthetic' default role v_reader",
    ] {
        sql(&mut admin, statement);
    }
    let identity = engine
        .internal_account_user("sys", "v_user", None)
        .unwrap()
        .unwrap()
        .session;
    let mut reader = engine.session_for_user(identity).unwrap();
    let query = "select id from v order by cosine_distance(a,'[1e-200,0]') limit 1";
    DECODED_ENTRIES.set(0);
    assert_eq!(reader.execute(query, &[], false).unwrap_err().code, 20101);
    assert_eq!(DECODED_ENTRIES.get(), 0);
    sql(&mut admin, "grant select on table default.v to v_reader");
    assert_eq!(sql(&mut reader, query).rows, [vec![Cell::Int(2)]]);
    assert_eq!(DECODED_ENTRIES.get(), 2);
    drop(reader);
    drop(admin);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn zero_temporal_comparison_keeps_nulls_and_hot_overlays_over_cold_blocks() {
    use crate::rocks::ReadableDatabase;
    use crate::storage::{
        View,
        column_layout::{SealBudget, try_auto_seal_table},
    };

    let path = test_path("zero-temporal");
    let engine = Engine::open(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    sql(
        &mut session,
        "CREATE TABLE events (id INT PRIMARY KEY, stamp TIMESTAMP(6), day DATE, KEY ix_stamp(stamp))",
    );
    sql(
        &mut session,
        "INSERT INTO events VALUES (1,NULL,NULL), (2,'2026-02-03 06:07:08.123456','2026-02-03')",
    );
    let db = engine.test_db();
    let schema = {
        let snapshot = db.begin_read().unwrap();
        let view = View::Read(&snapshot, 0, None);
        let _access = view.column_access();
        view.schema("default.events").unwrap()
    };
    assert!(
        try_auto_seal_table(
            db,
            0,
            schema.id.unwrap(),
            &schema.primary,
            1,
            16 * 1024 * 1024,
            SealBudget {
                max_rows: 10,
                max_bytes: 16 * 1024 * 1024,
                max_blocks: 1,
            },
        )
        .unwrap()
        .is_some()
    );

    sql(&mut session, "START TRANSACTION");
    sql(&mut session, "INSERT INTO events VALUES (3,NULL,NULL)");
    let query = "SELECT id, stamp = '0000-00-00 00:00:00.000000' AS eq, day = '0000-00-00' AS same_day FROM events WHERE stamp IS NULL OR stamp IN ('0000-00-00','2026-02-03 06:07:08.123456') ORDER BY id";
    crate::exec_guard::clear_physical_select_count();
    assert_eq!(
        sql(&mut session, query).rows,
        (1..=3)
            .map(|id| vec![Cell::Int(id), Cell::Null, Cell::Null])
            .collect::<Vec<_>>()
    );
    assert_eq!(crate::exec_guard::physical_select_count(), 1);
    let negative = "SELECT id FROM events WHERE NOT (stamp = '0000-00-00' OR day = '0000-00-00')";
    assert!(sql(&mut session, negative).rows.is_empty());
    sql(&mut session, "ROLLBACK");
    assert_eq!(sql(&mut session, query).rows.len(), 2);
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}
