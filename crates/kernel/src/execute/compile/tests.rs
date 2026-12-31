use crate::engine::Engine;

use crate::types::Cell;

fn exec(session: &mut crate::engine::Session, sql: &str) -> crate::types::Reply {
    session
        .execute(sql, &[], false)
        .unwrap_or_else(|err| panic!("{sql}: {} ({})", err.message, err.code))
}

#[test]
fn debt_join_or_does_not_duplicate_volatile_prefilters() {
    let path = std::env::temp_dir().join(format!(
        "mors-debt-join-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    exec(&mut session, "CREATE TABLE debt_join(id INT PRIMARY KEY)");
    exec(&mut session, "INSERT INTO debt_join VALUES (1),(2),(3)");
    for (sql, calls) in [
        (
            "SELECT a.id FROM debt_join a JOIN debt_join b ON a.id=b.id WHERE ((a.id+SLEEP(0)=1 AND b.id=1) OR (a.id+SLEEP(0)=2 AND b.id=2)) ORDER BY a.id",
            6,
        ),
        (
            "SELECT a.id FROM debt_join a JOIN debt_join b ON a.id=b.id AND ((a.id+SLEEP(0)=1 AND b.id=1) OR (a.id+SLEEP(0)=2 AND b.id=2)) ORDER BY a.id",
            6,
        ),
        (
            "SELECT a.id FROM debt_join a JOIN debt_join b ON a.id=b.id WHERE ((a.id+SLEEP(0)=1 AND b.id=1) OR (a.id+SLEEP(0)=2 AND b.id=2+SLEEP(0)*0)) ORDER BY a.id",
            9,
        ),
    ] {
        crate::expr::TEST_SLEEP_CALLS.set(0);
        assert_eq!(
            exec(&mut session, sql).rows,
            vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
        );
        assert_eq!(crate::expr::TEST_SLEEP_CALLS.get(), calls, "{sql}");
    }
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn debt_or_does_not_absorb_a_volatile_branch_into_a_public_common_term() {
    let path = std::env::temp_dir().join(format!(
        "mors-debt-or-absorb-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    exec(
        &mut session,
        "CREATE TABLE debt_or_absorb(id INT PRIMARY KEY)",
    );
    exec(
        &mut session,
        "INSERT INTO debt_or_absorb VALUES (1),(2),(3)",
    );
    crate::expr::TEST_SLEEP_CALLS.set(0);
    let rows = exec(
        &mut session,
        "SELECT id FROM debt_or_absorb WHERE (id+SLEEP(0)=1 AND id=1) OR id=1",
    )
    .rows;
    assert_eq!(rows, vec![vec![Cell::Int(1)]]);
    assert_eq!(crate::expr::TEST_SLEEP_CALLS.get(), 3);
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn debt_secondary_lookup_charges_candidate_keys_and_releases_them() {
    use crate::batch::lease::Budget;
    use crate::execute::route::TEST_PARENT_BUDGET;

    let path = std::env::temp_dir().join(format!(
        "mors-debt-index-budget-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let engine = Engine::open(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    exec(
        &mut session,
        "CREATE TABLE debt_index_budget(id VARCHAR(604) PRIMARY KEY, k INT)",
    );
    exec(
        &mut session,
        "CREATE INDEX debt_index_budget_k ON debt_index_budget(k)",
    );
    for id in 0..256 {
        exec(
            &mut session,
            &format!("INSERT INTO debt_index_budget VALUES ('{id:0604}', 1)"),
        );
    }
    exec(
        &mut session,
        "CREATE TABLE debt_sorted_budget(id INT PRIMARY KEY, k INT)",
    );
    exec(
        &mut session,
        "CREATE INDEX debt_sorted_budget_k ON debt_sorted_budget(k)",
    );
    for id in 0..256 {
        exec(
            &mut session,
            &format!("INSERT INTO debt_sorted_budget VALUES ({id}, 1)"),
        );
    }

    let parent = Budget::new(96 * 1024);
    TEST_PARENT_BUDGET.with(|slot| slot.replace(Some(parent.clone())));
    let error = session
        .execute(
            "SELECT id FROM debt_index_budget WHERE k=1 LIMIT 1",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!(error.code, 1037);
    assert_eq!(parent.used(), 0);

    let sorted_parent = Budget::new(8 * 1024);
    TEST_PARENT_BUDGET.with(|slot| slot.replace(Some(sorted_parent.clone())));
    let error = session
        .execute(
            "SELECT id FROM debt_sorted_budget WHERE k=1 LIMIT 1",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!(error.code, 1037);
    assert_eq!(sorted_parent.used(), 0);

    let ample = Budget::new(2 * 1024 * 1024);
    TEST_PARENT_BUDGET.with(|slot| slot.replace(Some(ample.clone())));
    assert_eq!(
        exec(
            &mut session,
            "SELECT id FROM debt_index_budget WHERE k=1 LIMIT 1",
        )
        .rows
        .len(),
        1
    );
    assert_eq!(
        exec(
            &mut session,
            "SELECT id FROM debt_sorted_budget WHERE k=1 LIMIT 1",
        )
        .rows
        .len(),
        1
    );
    assert_eq!(ample.used(), 0);
    session
        .cancel
        .store(true, std::sync::atomic::Ordering::Release);
    let cancelled = session
        .execute(
            "SELECT id FROM debt_index_budget WHERE k=1 LIMIT 1",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!(cancelled.code, 1317);
    assert_eq!(ample.used(), 0);
    session
        .cancel
        .store(false, std::sync::atomic::Ordering::Release);
    TEST_PARENT_BUDGET.with(|slot| slot.replace(None));
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

fn assert_prepared_parity(session: &mut crate::engine::Session, sql: &str) {
    super::lower::TEST_LOWERED.set(0);
    crate::exec_guard::clear_physical_select_count();
    let described = session
        .execute(sql, &[], true)
        .unwrap_or_else(|error| panic!("{sql}: {error:?}"));
    assert!(described.rows.is_empty(), "{sql}");
    assert_eq!(crate::exec_guard::physical_select_count(), 0, "{sql}");
    assert_eq!(super::lower::TEST_LOWERED.get(), 0, "{sql}");
    let actual = exec(session, sql);
    assert!(super::lower::TEST_LOWERED.get() > 0, "{sql}");
    assert_eq!(
        serde_json::to_value(actual.columns).unwrap(),
        serde_json::to_value(described.columns).unwrap(),
        "{sql}"
    );
    assert_eq!(crate::exec_guard::physical_select_count(), 1, "{sql}");
}

#[test]
fn w4_p2_general_physical_plan_multi_join_agg_sort_prepares_and_executes() {
    struct ParentBudgetGuard;
    impl Drop for ParentBudgetGuard {
        fn drop(&mut self) {
            crate::execute::route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = None);
        }
    }
    let parent_budget = crate::batch::lease::Budget::new(128 * 1024 * 1024);
    crate::execute::route::TEST_PARENT_BUDGET
        .with(|slot| *slot.borrow_mut() = Some(parent_budget.clone()));
    let _budget_guard = ParentBudgetGuard;

    let path = std::env::temp_dir().join(format!(
        "mors-w4-p2-general-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&path);
    let engine = Engine::open(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();

    for stmt in [
        "CREATE TABLE grp (id INT PRIMARY KEY, label VARCHAR(24), tag VARCHAR(24))",
        "CREATE TABLE mid (id INT PRIMARY KEY, grp_id INT, code BIGINT)",
        "CREATE TABLE leaf (k1 INT, k2 INT, mid_id INT, price DECIMAL(10,2), disc DECIMAL(4,2), dt DATE, flag VARCHAR(4), qty INT, PRIMARY KEY(k1, k2))",
        "INSERT INTO grp VALUES (1,'alpha','warm-red'),(2,'beta','cool-blue'),(3,NULL,'warm-gold')",
        "INSERT INTO mid VALUES (10,1,100),(20,2,200),(30,1,300),(40,3,400),(50,NULL,500)",
        "INSERT INTO leaf VALUES \
             (1,1,10,10.00,0.10,'2024-03-01','A',2),\
             (1,2,10,20.00,0.00,'2024-07-15','A',3),\
             (2,1,20,30.00,0.20,'2025-01-10','B',5),\
             (2,2,30,15.50,0.10,'2025-05-01','A',NULL),\
             (3,1,40,NULL,0.05,'2024-11-20','C',4),\
             (3,2,NULL,99.00,0.00,'2024-01-01','A',1)",
    ] {
        exec(&mut session, stmt);
    }
    // Seal into cold blocks, then apply hot overlay rows to exercise mixed cold+hot scan.
    {
        use crate::kv::ReadableDatabase;
        use crate::storage::{
            View,
            column_layout::{SealBudget, try_auto_seal_table},
            column_mvcc::CommitOutcome,
        };
        let db = engine.test_db();
        for table_name in ["default.leaf", "default.mid"] {
            let snapshot = db.begin_read().unwrap();
            let view = View::Read(&snapshot, 0, None);
            let access = view.column_access();
            let schema = view.schema(table_name).unwrap();
            drop(access);
            drop(snapshot);
            assert!(matches!(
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
                        max_blocks: 128,
                    },
                )
                .unwrap(),
                Some(CommitOutcome::Committed(_))
            ));
        }
    }
    exec(
        &mut session,
        "INSERT INTO leaf VALUES (4,1,30,40.00,0.25,'2024-08-08','B',6)",
    );
    exec(
        &mut session,
        "UPDATE leaf SET qty = 7 WHERE k1 = 1 AND k2 = 1",
    );

    // 1. Multi-table INNER JOIN + DP join order + column pruning + LIKE + arithmetic + GROUP BY + ORDER BY + LIMIT
    assert_prepared_parity(
        &mut session,
        "SELECT g.label, EXTRACT(YEAR FROM l.dt) AS yr, COUNT(*) AS cnt, COUNT(l.price) AS pcnt, \
             SUM(l.price * (1 - l.disc)) AS net, MIN(l.qty) AS mn, MAX(l.qty) AS mx \
             FROM leaf l \
             INNER JOIN mid m ON l.mid_id = m.id \
             INNER JOIN grp g ON m.grp_id = g.id \
             WHERE g.tag LIKE '%warm%' AND l.dt >= DATE '2024-01-01' \
             GROUP BY g.label, yr \
             ORDER BY yr DESC, g.label ASC LIMIT 10",
    );

    // 2. Comma join syntax + post-join DECIMAL residual + ordinal ORDER BY + OFFSET/LIMIT
    assert_prepared_parity(
        &mut session,
        "SELECT g.id, SUM(l.qty) AS total_qty, SUM(l.price + l.disc) AS sum_pd \
             FROM grp g, mid m, leaf l \
             WHERE g.id = m.grp_id AND m.id = l.mid_id AND m.code > 100 AND (l.price + l.disc) > 10.00 \
             GROUP BY g.id \
             ORDER BY 2 DESC, 1 ASC LIMIT 1 OFFSET 1",
    );

    // 3. Ungrouped aggregates on multi-table join returning empty set (COUNT(*)=0, others NULL)
    assert_prepared_parity(
        &mut session,
        "SELECT COUNT(*), COUNT(l.price), SUM(l.price), MIN(l.dt), MAX(l.flag) \
             FROM leaf l INNER JOIN mid m ON l.mid_id = m.id \
             WHERE m.code > 99999",
    );

    // 4. Grouped aggregates returning empty set (0 rows)
    assert_prepared_parity(
        &mut session,
        "SELECT l.flag, COUNT(*) FROM leaf l WHERE l.k1 < 0 GROUP BY l.flag",
    );

    // 5. Single-table GROUP BY with NULL group keys and multi-column aggregates
    assert_prepared_parity(
        &mut session,
        "SELECT flag, COUNT(*), COUNT(price), SUM(price * (1 - disc)), MIN(dt), MAX(qty) \
             FROM leaf GROUP BY flag ORDER BY flag ASC",
    );

    // 6. Single-table scan + filter + projection + ORDER BY + LIMIT without aggregates
    assert_prepared_parity(
        &mut session,
        "SELECT k1, k2, price - disc AS adj, dt FROM leaf WHERE price IS NOT NULL ORDER BY adj DESC, k1 ASC, k2 ASC LIMIT 4 OFFSET 1",
    );

    // 7. Outer joins and DISTINCT share the same column definitions at prepare and execute.
    assert_prepared_parity(
        &mut session,
        "SELECT l.k1, m.code FROM leaf l LEFT JOIN mid m ON l.mid_id = m.id ORDER BY l.k1, l.k2",
    );
    assert_prepared_parity(&mut session, "SELECT DISTINCT flag FROM leaf ORDER BY flag");
    assert_prepared_parity(
        &mut session,
        "SELECT l.k1, m.code FROM leaf l RIGHT JOIN mid m ON l.mid_id = m.id ORDER BY l.k1, m.code",
    );

    // 8. Composite integer equi-join + NULL join keys excluded
    exec(
        &mut session,
        "CREATE TABLE comp (a INT, b INT, note VARCHAR(16))",
    );
    exec(
        &mut session,
        "INSERT INTO comp VALUES (1,1,'hit1'),(1,2,'hit2'),(4,1,'hit4'),(NULL,1,'null')",
    );
    assert_prepared_parity(
        &mut session,
        "SELECT c.note, l.qty FROM comp c INNER JOIN leaf l ON c.a = l.k1 AND c.b = l.k2 ORDER BY c.note",
    );
    assert_eq!(
            exec(
                &mut session,
                "SELECT c.note FROM comp c INNER JOIN leaf l ON c.a = l.k1 AND c.b = l.k2 ORDER BY c.note"
            )
            .rows,
            vec![
                vec![Cell::Text("hit1".into())],
                vec![Cell::Text("hit2".into())],
                vec![Cell::Text("hit4".into())],
            ]
        );

    assert_eq!(parent_budget.used(), 0);
    drop(_budget_guard);
    drop(session);
    drop(engine);
    let _ = std::fs::remove_dir_all(&path);
}

#[test]
fn s2b_operators_expressions_left_join_cte_subquery_parity() {
    struct CleanupGuard;
    impl Drop for CleanupGuard {
        fn drop(&mut self) {
            crate::execute::spill::TEST_FORCE_JOIN_SPILL_BYTES.set(None);
            crate::execute::spill::TEST_FORCE_AGG_SPILL_BYTES.set(None);
            crate::execute::spill::TEST_FORCE_SORT_SPILL_BYTES.set(None);
            crate::execute::route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = None);
        }
    }
    let parent_budget = crate::batch::lease::Budget::new(128 * 1024 * 1024);
    crate::execute::route::TEST_PARENT_BUDGET
        .with(|slot| *slot.borrow_mut() = Some(parent_budget.clone()));
    let _guard = CleanupGuard;

    let path = std::env::temp_dir().join(format!(
        "mors-s2b-compile-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&path);
    let engine = Engine::open(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();

    for stmt in [
        "CREATE TABLE orders_t (oid INT, cust_id INT, tag VARCHAR(32), dt DATE, amt DECIMAL(12,2), ship VARCHAR(16))",
        "CREATE TABLE cust_t (cid INT, code VARCHAR(32), dt DATE, credit DECIMAL(12,2), seg VARCHAR(16))",
        "INSERT INTO cust_t VALUES \
                (1,'C01','1995-03-10',100.50,'GOLD'), \
                (2,'C02','1995-03-20',200.00,'SILVER'), \
                (3,'C03','1995-04-01',50.25,'BRONZE'), \
                (4,'C04','1995-05-01',NULL,'NONE')",
        "INSERT INTO orders_t VALUES \
                (10,1,'alpha-ship','1995-03-10',40.00,'AIR'), \
                (11,1,'alpha-rail','1995-03-11',60.50,'RAIL'), \
                (12,2,'beta-air','1995-03-20',125.00,'GOLD'), \
                (13,2,'beta-sea','1995-03-21',75.00,'SEA'), \
                (14,9,'orphan','1995-04-01',10.00,'MAIL'), \
                (15,NULL,'null-cust','1995-04-02',20.00,'AIR')",
    ] {
        exec(&mut session, stmt);
    }

    // Piece-by-piece + combined: AVG, COUNT(DISTINCT), CASE, SUBSTRING/SUBSTR, division, DATE +- INTERVAL, HAVING, ORDER BY
    assert_prepared_parity(
        &mut session,
        "SELECT AVG(amt), COUNT(DISTINCT ship) FROM orders_t",
    );
    assert_prepared_parity(
        &mut session,
        "SELECT SUM(CASE WHEN ship = 'AIR' THEN amt ELSE 0 END) FROM orders_t",
    );
    assert_prepared_parity(&mut session, "SELECT SUM(amt) / SUM(amt) FROM orders_t");
    assert_prepared_parity(
        &mut session,
        "SELECT oid FROM orders_t WHERE dt >= DATE '1995-03-15' - INTERVAL '10' DAY ORDER BY oid",
    );
    assert_prepared_parity(
        &mut session,
        "SELECT oid FROM orders_t WHERE ((ship IN ('AIR', 'RAIL') AND amt BETWEEN 30.00 AND 150.00) OR (NOT (ship = 'MAIL') AND SUBSTRING(tag, 1, 4) = 'beta')) ORDER BY oid",
    );
    assert_prepared_parity(
        &mut session,
        "SELECT o.cust_id, AVG(o.amt) AS avg_amt, COUNT(DISTINCT o.ship) AS ship_cnt, \
                    SUM(CASE WHEN o.ship = 'AIR' THEN o.amt ELSE 0 END) / SUM(o.amt) AS air_share \
             FROM orders_t o \
             WHERE o.cust_id IS NOT NULL \
               AND o.dt >= DATE '1995-03-15' - INTERVAL '10' DAY \
               AND ((o.ship IN ('AIR', 'RAIL') AND o.amt BETWEEN 30.00 AND 150.00) \
                    OR (NOT (o.ship = 'MAIL') AND SUBSTRING(o.tag, 1, 4) = 'beta')) \
             GROUP BY o.cust_id \
             HAVING COUNT(DISTINCT o.ship) >= 1 \
             ORDER BY AVG(o.amt) DESC, o.cust_id ASC",
    );
    assert_prepared_parity(
        &mut session,
        "SELECT o.oid FROM orders_t o ORDER BY SUBSTR(o.tag, 2, 4) ASC, o.oid DESC",
    );

    // Division by zero in SELECT matches Legacy NULL semantics on Vector
    assert_prepared_parity(&mut session, "SELECT amt / 0 FROM orders_t WHERE oid = 10");

    // Unordered LIMIT/OFFSET + DISTINCT

    crate::exec_guard::clear_physical_select_count();
    let limited = exec(&mut session, "SELECT oid FROM orders_t LIMIT 3 OFFSET 1");
    assert_eq!(crate::exec_guard::physical_select_count(), 1);
    assert_eq!(limited.rows.len(), 3);

    assert_prepared_parity(
        &mut session,
        "SELECT DISTINCT ship FROM orders_t WHERE ship IS NOT NULL ORDER BY ship",
    );

    // LEFT JOIN (in-memory & forced spill) + ON residual + ON right-side pushdown
    let left_queries = [
        "SELECT c.cid, o.oid, o.amt FROM cust_t c LEFT JOIN orders_t o ON c.cid = o.cust_id AND o.amt > 50 ORDER BY c.cid, o.oid",
        "SELECT c.cid, COUNT(o.oid) AS oc FROM cust_t c LEFT JOIN orders_t o ON c.cid = o.cust_id AND o.ship <> 'MAIL' GROUP BY c.cid ORDER BY c.cid",
        // Text, Date, and Decimal equi-joins
        "SELECT o.oid, c.seg FROM orders_t o INNER JOIN cust_t c ON o.dt = c.dt ORDER BY o.oid, c.cid",
        "SELECT o.oid, c.code FROM orders_t o INNER JOIN cust_t c ON o.amt = c.credit ORDER BY o.oid",
        "SELECT o.oid, c.code FROM orders_t o INNER JOIN cust_t c ON o.ship = c.seg ORDER BY o.oid, c.cid",
        // Derived table with column rename list + multi-ref CTE via SpoolNode
        "SELECT s.k, s.total_amt FROM (SELECT cust_id, SUM(amt) FROM orders_t WHERE cust_id IS NOT NULL GROUP BY cust_id) AS s(k, total_amt) ORDER BY s.k",
        "WITH sums AS (SELECT cust_id AS cid, SUM(amt) AS tot FROM orders_t WHERE cust_id IS NOT NULL GROUP BY cust_id) \
             SELECT c.cid, a.tot, b.tot FROM cust_t c LEFT JOIN sums a ON c.cid = a.cid LEFT JOIN sums b ON c.cid = b.cid AND b.tot > 100 ORDER BY c.cid",
        // Uncorrelated scalar subquery (1 row and empty -> NULL) + IN/NOT IN subquery
        "SELECT oid, amt FROM orders_t WHERE amt > (SELECT AVG(amt) FROM orders_t) ORDER BY oid",
        "SELECT oid, (SELECT MAX(credit) FROM cust_t WHERE cid < 0) AS empty_max FROM orders_t ORDER BY oid",
        "SELECT cid FROM cust_t WHERE cid IN (SELECT cust_id FROM orders_t WHERE ship = 'AIR') ORDER BY cid",
        "SELECT cid FROM cust_t WHERE cid NOT IN (SELECT cust_id FROM orders_t WHERE cust_id IS NOT NULL AND ship = 'RAIL') ORDER BY cid",
        "SELECT oid FROM orders_t WHERE oid IN (SELECT cid FROM cust_t WHERE cid < 0)",
    ];
    for sql in left_queries {
        assert_prepared_parity(&mut session, sql);
    }

    // Forced spill on LEFT JOIN + Spool + Agg + Sort (verify SpoolNode materializes once)
    crate::execute::spill::TEST_FORCE_JOIN_SPILL_BYTES.set(Some(64));
    crate::execute::spill::TEST_FORCE_AGG_SPILL_BYTES.set(Some(64));
    crate::execute::spill::TEST_FORCE_SORT_SPILL_BYTES.set(Some(64));
    crate::execute::physical::TEST_SPOOL_MATERIALIZATIONS.set(0);
    assert_prepared_parity(
        &mut session,
        "WITH cte AS (SELECT cust_id AS cid, COUNT(*) AS cnt, SUM(amt) AS tot FROM orders_t GROUP BY cust_id) \
             SELECT c.cid, a.cnt, b.tot FROM cust_t c LEFT JOIN cte a ON c.cid = a.cid LEFT JOIN cte b ON c.cid = b.cid ORDER BY c.cid",
    );
    assert_eq!(
        crate::execute::physical::TEST_SPOOL_MATERIALIZATIONS.get(),
        1
    );
    crate::execute::spill::TEST_FORCE_JOIN_SPILL_BYTES.set(None);
    crate::execute::spill::TEST_FORCE_AGG_SPILL_BYTES.set(None);
    crate::execute::spill::TEST_FORCE_SORT_SPILL_BYTES.set(None);

    // NOT IN (SELECT col WITH NULL) must return 0 rows per SQL-3VL
    assert_prepared_parity(
        &mut session,
        "SELECT cid FROM cust_t WHERE cid NOT IN (SELECT cust_id FROM orders_t)",
    );

    // Scalar cardinality is checked during execution.
    let mut codes = Vec::new();
    for prepare in [true, false] {
        let result = session.execute(
            "SELECT oid FROM orders_t WHERE amt = (SELECT credit FROM cust_t)",
            &[],
            prepare,
        );
        if prepare {
            assert!(result.unwrap().rows.is_empty());
        } else {
            let error = result.unwrap_err();
            codes.push(error.code);
        }
    }
    assert_eq!(codes, vec![20101]);

    assert_eq!(parent_budget.used(), 0);
    drop(_guard);
    drop(session);
    drop(engine);
    let _ = std::fs::remove_dir_all(&path);
}

#[test]
fn s2c_correlated_subquery_semi_anti_agg_parity() {
    struct CleanupGuard;
    impl Drop for CleanupGuard {
        fn drop(&mut self) {
            crate::execute::spill::TEST_FORCE_JOIN_SPILL_BYTES.set(None);
            crate::execute::spill::TEST_FORCE_AGG_SPILL_BYTES.set(None);
            crate::execute::spill::TEST_FORCE_SORT_SPILL_BYTES.set(None);
            crate::execute::route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = None);
        }
    }
    let parent_budget = crate::batch::lease::Budget::new(128 * 1024 * 1024);
    crate::execute::route::TEST_PARENT_BUDGET
        .with(|slot| *slot.borrow_mut() = Some(parent_budget.clone()));
    let _guard = CleanupGuard;

    let path = std::env::temp_dir().join(format!(
        "mors-s2c-compile-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&path);
    let engine = Engine::open(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();

    for stmt in [
        "CREATE TABLE c_cust (c_custkey INT, c_name VARCHAR(32), c_acctbal DECIMAL(12,2), c_phone VARCHAR(16))",
        "CREATE TABLE c_orders (o_orderkey INT, o_custkey INT, o_status VARCHAR(8))",
        "CREATE TABLE c_line (l_orderkey INT, l_partkey INT, l_suppkey INT, l_qty DECIMAL(12,2), l_commit DATE, l_receipt DATE)",
        "CREATE TABLE c_part (p_partkey INT, p_brand VARCHAR(16))",
        "CREATE TABLE c_ps (ps_partkey INT, ps_suppkey INT, ps_cost DECIMAL(12,2), ps_avail INT)",
        "INSERT INTO c_cust VALUES \
                (1,'A',100.00,'24-111'),(2,'B',200.00,'33-222'),(3,'C',50.00,'24-333'),(4,'D',300.00,'99-444'),(NULL,'N',10.00,'24-000')",
        "INSERT INTO c_orders VALUES \
                (10,1,'F'),(11,1,'O'),(12,3,'F'),(13,NULL,'F'),(14,2,'F')",
        "INSERT INTO c_line VALUES \
                (10,100,1,10.00,'1995-01-01','1995-01-05'),\
                (10,100,2,20.00,'1995-01-05','1995-01-02'),\
                (10,100,2,30.00,'1995-01-01','1995-01-10'),\
                (11,101,1,40.00,'1995-01-01','1995-01-05'),\
                (12,100,3,5.00,'1995-01-10','1995-01-05'),\
                (14,101,1,50.00,'1995-01-01','1995-01-03'),\
                (14,101,3,60.00,'1995-01-05','1995-01-02'),\
                (NULL,100,1,99.00,'1995-01-01','1995-01-05')",
        "INSERT INTO c_part VALUES (100,'B1'),(101,'B1'),(102,'B2'),(NULL,'B1')",
        "INSERT INTO c_ps VALUES (100,1,10.00,10),(100,2,25.00,20),(100,3,10.00,5),(101,1,15.00,50),(102,1,5.00,10)",
    ] {
        exec(&mut session, stmt);
    }

    let vector_queries = [
        // Correlated EXISTS & NOT EXISTS (including NULL keys and duplicate build keys)
        "SELECT o.o_orderkey FROM c_orders o WHERE EXISTS (SELECT * FROM c_line l WHERE l.l_orderkey = o.o_orderkey AND l.l_commit < l.l_receipt) ORDER BY o.o_orderkey",
        "SELECT c.c_name FROM c_cust c WHERE NOT EXISTS (SELECT * FROM c_orders o WHERE o.o_custkey = c.c_custkey) ORDER BY c.c_name",
        // Q21-style Semi + Anti with <> residual and same-table correlation alias
        "SELECT l1.l_orderkey, l1.l_suppkey FROM c_line l1 \
             WHERE EXISTS (SELECT * FROM c_line l2 WHERE l2.l_orderkey = l1.l_orderkey AND l2.l_suppkey <> l1.l_suppkey) \
               AND NOT EXISTS (SELECT * FROM c_line l3 WHERE l3.l_orderkey = l1.l_orderkey AND l3.l_suppkey <> l1.l_suppkey AND l3.l_receipt > l3.l_commit) \
             ORDER BY l1.l_orderkey, l1.l_suppkey",
        // Q17-style correlated AVG with multiplier and same-name table shadowing (unqualified l_partkey)
        "SELECT p.p_partkey, SUM(l.l_qty) FROM c_part p, c_line l \
             WHERE p.p_partkey = l.l_partkey AND p.p_brand = 'B1' \
               AND l.l_qty < (SELECT 0.5 * AVG(l_qty) FROM c_line WHERE l_partkey = p.p_partkey) \
             GROUP BY p.p_partkey ORDER BY p.p_partkey",
        // Q2-style MIN over multi-table join
        "SELECT p.p_partkey, ps.ps_suppkey, ps.ps_cost FROM c_part p, c_ps ps \
             WHERE p.p_partkey = ps.ps_partkey \
               AND ps.ps_cost = (SELECT MIN(ps_cost) FROM c_ps WHERE ps_partkey = p.p_partkey) \
             ORDER BY p.p_partkey, ps.ps_suppkey",
        // Q20-style multi-key correlated SUM nested inside IN subquery
        "SELECT ps.ps_partkey, ps.ps_suppkey FROM c_ps ps \
             WHERE ps.ps_partkey IN (SELECT p_partkey FROM c_part WHERE p_brand = 'B1') \
               AND ps.ps_avail > (SELECT 0.5 * SUM(l_qty) FROM c_line WHERE l_partkey = ps_partkey AND l_suppkey = ps_suppkey) \
             ORDER BY ps.ps_partkey, ps.ps_suppkey",
        // Q22-style derived table with uncorrelated AVG + correlated NOT EXISTS
        "SELECT cs.code, COUNT(*) AS cnt FROM ( \
                SELECT SUBSTRING(c_phone FROM 1 FOR 2) AS code, c_acctbal \
                FROM c_cust \
                WHERE c_acctbal > (SELECT AVG(c_acctbal) FROM c_cust WHERE c_acctbal > 0) \
                  AND NOT EXISTS (SELECT * FROM c_orders WHERE o_custkey = c_custkey) \
             ) AS cs GROUP BY cs.code ORDER BY cs.code",
        // Unmatched NULL & empty build check for Anti
        "SELECT c.c_name FROM c_cust c WHERE NOT EXISTS (SELECT * FROM c_orders o WHERE o.o_custkey = c.c_custkey AND o.o_status = 'Z') ORDER BY c.c_name",
    ];

    for sql in &vector_queries {
        assert_prepared_parity(&mut session, sql);
    }

    // Verify spill path works for Semi/Anti (with & without residual) and ScalarAgg
    crate::execute::spill::TEST_FORCE_JOIN_SPILL_BYTES.set(Some(64));
    crate::execute::spill::TEST_FORCE_AGG_SPILL_BYTES.set(Some(64));
    for sql in &vector_queries {
        assert_prepared_parity(&mut session, sql);
    }
    crate::execute::spill::TEST_FORCE_JOIN_SPILL_BYTES.set(None);
    crate::execute::spill::TEST_FORCE_AGG_SPILL_BYTES.set(None);

    let count_sql = "SELECT c.c_custkey FROM c_cust c WHERE 0 = (SELECT COUNT(*) FROM c_orders o WHERE o.o_custkey = c.c_custkey) ORDER BY c.c_custkey";
    assert_prepared_parity(&mut session, count_sql);
    crate::exec_guard::reset_stats();
    crate::execute::subquery::TEST_BUILD_ROWS.set(0);
    let result = exec(&mut session, count_sql);
    assert!(!result.rows.is_empty());
    assert!(crate::execute::subquery::TEST_BUILD_ROWS.get() > 0);

    assert_eq!(parent_budget.used(), 0);
    drop(_guard);
    drop(session);
    drop(engine);
    let _ = std::fs::remove_dir_all(&path);
}

#[test]
fn phase_a_cut2_single_table_aggregates_distinct_window_and_dual_parity() {
    struct ParentBudgetGuard;
    impl Drop for ParentBudgetGuard {
        fn drop(&mut self) {
            crate::execute::route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = None);
        }
    }
    let parent_budget = crate::batch::lease::Budget::new(128 * 1024 * 1024);
    crate::execute::route::TEST_PARENT_BUDGET
        .with(|slot| *slot.borrow_mut() = Some(parent_budget.clone()));
    let _guard = ParentBudgetGuard;

    let path = std::env::temp_dir().join(format!(
        "mors-p2-single-table-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = Engine::open(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();

    for stmt in [
        "CREATE TABLE p2_t (id INT PRIMARY KEY, grp VARCHAR(16), v INT, f DOUBLE, d DECIMAL(10, 2), b VARBINARY(8), s VARCHAR(32))",
        "CREATE TABLE p2_empty (id INT PRIMARY KEY, grp VARCHAR(16), v INT)",
        "INSERT INTO p2_t VALUES \
                (1, 'a', 10, 1.5, 10.25, X'0f', 'x'), \
                (2, 'a', 20, 2.5, 20.50, X'03', 'y'), \
                (3, 'a', 20, 2.5, 20.50, X'07', 'x'), \
                (4, 'b', 5, 0.0, 5.00, X'0a', 'z'), \
                (5, 'b', NULL, -0.0, NULL, NULL, NULL), \
                (6, NULL, 100, 3.5, 100.00, X'01', 'w')",
    ] {
        exec(&mut session, stmt);
    }

    let vector_queries = [
        // Full aggregates: MEDIAN, BIT_AND/OR/XOR, STDDEV*/VAR*, ANY_VALUE, GROUP_CONCAT
        "SELECT grp, MEDIAN(v), MEDIAN(DISTINCT v), MEDIAN(d) FROM p2_t GROUP BY grp ORDER BY grp",
        "SELECT BIT_AND(v), BIT_OR(v), BIT_XOR(v), BIT_AND(b), BIT_OR(b), BIT_XOR(b) FROM p2_t",
        "SELECT grp, STDDEV(v), STDDEV_POP(v), STDDEV_SAMP(v), VAR_POP(v), VAR_SAMP(v), VARIANCE(v) FROM p2_t GROUP BY grp ORDER BY grp",
        "SELECT STDDEV(DISTINCT v), VAR_SAMP(DISTINCT d) FROM p2_t",
        "SELECT grp, ANY_VALUE(s), GROUP_CONCAT(s SEPARATOR '|') FROM p2_t GROUP BY grp ORDER BY grp",
        "SELECT grp, GROUP_CONCAT(DISTINCT s SEPARATOR ';'), GROUP_CONCAT(id, s) FROM p2_t GROUP BY grp ORDER BY grp",
        // DISTINCT aggregates
        "SELECT grp, SUM(DISTINCT v), AVG(DISTINCT v), SUM(DISTINCT d), AVG(DISTINCT d), MIN(DISTINCT v), MAX(DISTINCT v) FROM p2_t GROUP BY grp ORDER BY grp",
        // Empty set aggregates
        "SELECT COUNT(*), SUM(v), MEDIAN(v), STDDEV(v), BIT_AND(v), GROUP_CONCAT(grp) FROM p2_empty",
        // SELECT DISTINCT (including Float and ORDER BY)
        "SELECT DISTINCT grp, s FROM p2_t ORDER BY grp, s",
        "SELECT DISTINCT f FROM p2_t ORDER BY f",
        // Complex HAVING & post-agg expressions
        "SELECT grp, SUM(v) + COUNT(v) AS total, COALESCE(SUM(v), 0) FROM p2_t GROUP BY grp HAVING SUM(v) + COUNT(v) > 10 ORDER BY total DESC",
        // Window functions (ROW_NUMBER, COUNT, SUM, MIN, MAX, FIRST_VALUE)
        "SELECT id, grp, v, \
                ROW_NUMBER() OVER (PARTITION BY grp ORDER BY v, id) AS rn, \
                COUNT(*) OVER (PARTITION BY grp) AS cnt, \
                SUM(v) OVER (PARTITION BY grp ORDER BY id) AS run_sum, \
                MIN(v) OVER (PARTITION BY grp) AS min_v, \
                MAX(v) OVER (PARTITION BY grp) AS max_v, \
                FIRST_VALUE(v) OVER (PARTITION BY grp ORDER BY id) AS fv \
             FROM p2_t ORDER BY id",
        "SELECT id, ROW_NUMBER() OVER (ORDER BY v) FROM p2_empty ORDER BY id",
        // No FROM / DUAL / SLEEP / ORDER BY alias & ordinal / LIMIT / OFFSET
        "SELECT 1 + 2 AS c, SLEEP(0.001)",
        "SELECT 42 FROM DUAL",
        "SELECT id, v + 1 AS v1 FROM p2_t ORDER BY 2 DESC, id ASC LIMIT 3 OFFSET 1",
        "SELECT id, v FROM p2_t WHERE v IS NOT NULL ORDER BY v DESC, id LIMIT 2 OFFSET 1",
    ];

    for sql in &vector_queries {
        assert_prepared_parity(&mut session, sql);
    }

    // Aggregate + Window combined (supported in vector executor)

    crate::exec_guard::clear_physical_select_count();
    let agg_win = exec(
        &mut session,
        "SELECT grp, SUM(v) AS sv, ROW_NUMBER() OVER (ORDER BY SUM(v) DESC, grp) AS rn FROM p2_t GROUP BY grp ORDER BY rn",
    );
    assert_eq!(crate::exec_guard::physical_select_count(), 1);
    assert_eq!(
        agg_win.rows,
        vec![
            vec![Cell::Null, Cell::Int(100), Cell::Int(1)],
            vec![Cell::Text("a".into()), Cell::Int(50), Cell::Int(2)],
            vec![Cell::Text("b".into()), Cell::Int(5), Cell::Int(3)],
        ]
    );

    // Verify spill path works for new aggregates & DISTINCT
    crate::execute::spill::TEST_FORCE_AGG_SPILL_BYTES.set(Some(64));
    for sql in [
        "SELECT grp, MEDIAN(v), STDDEV_SAMP(v), BIT_XOR(v), GROUP_CONCAT(DISTINCT s SEPARATOR ';'), SUM(DISTINCT v) FROM p2_t GROUP BY grp ORDER BY grp",
        "SELECT DISTINCT grp, s FROM p2_t ORDER BY grp, s",
    ] {
        assert_prepared_parity(&mut session, sql);
    }
    crate::execute::spill::TEST_FORCE_AGG_SPILL_BYTES.set(None);

    assert_eq!(parent_budget.used(), 0);
    drop(_guard);
    drop(session);
    drop(engine);
    let _ = std::fs::remove_dir_all(&path);
}

#[test]
fn p2_window_spill_budget_and_no_legacy_fallback() {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            crate::exec_guard::clear_physical_select_count();
            crate::execute::spill::TEST_FORCE_SORT_SPILL_BYTES.set(None);
            crate::execute::route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = None);
        }
    }
    let _guard = Reset;
    let parent_budget = crate::batch::lease::Budget::new(128 * 1024 * 1024);
    crate::execute::route::TEST_PARENT_BUDGET
        .with(|slot| *slot.borrow_mut() = Some(parent_budget.clone()));

    let path = std::env::temp_dir().join(format!("mors-p2-win-spill-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    let engine = Engine::open(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();

    exec(
        &mut session,
        "CREATE TABLE wt(id INT PRIMARY KEY, grp VARCHAR(8), v INT)",
    );
    exec(
        &mut session,
        "INSERT INTO wt VALUES (1, 'a', 10), (2, 'a', 20), (3, 'b', 5), (4, 'b', 15), (5, NULL, 7)",
    );

    // Each single-table query runs one physical plan.

    for sql in [
        "SELECT grp, SUM(v) FROM wt GROUP BY grp ORDER BY grp",
        "SELECT DISTINCT grp FROM wt ORDER BY grp",
        "SELECT id, ROW_NUMBER() OVER (PARTITION BY grp ORDER BY id) FROM wt ORDER BY id",
    ] {
        crate::exec_guard::clear_physical_select_count();
        let _ = exec(&mut session, sql);
        assert_eq!(
            crate::exec_guard::physical_select_count(),
            1,
            "physical execution count for: {sql}"
        );
    }

    // Force WindowOp spill via ExternalSortRuns and verify exact results.
    crate::execute::spill::TEST_FORCE_SORT_SPILL_BYTES.set(Some(64));
    let rn = exec(
        &mut session,
        "SELECT id, ROW_NUMBER() OVER (PARTITION BY grp ORDER BY id) AS rn FROM wt ORDER BY id",
    );
    assert_eq!(
        rn.rows,
        vec![
            vec![Cell::Int(1), Cell::Int(1)],
            vec![Cell::Int(2), Cell::Int(2)],
            vec![Cell::Int(3), Cell::Int(1)],
            vec![Cell::Int(4), Cell::Int(2)],
            vec![Cell::Int(5), Cell::Int(1)],
        ]
    );
    let running = exec(
        &mut session,
        "SELECT id, SUM(v) OVER (PARTITION BY grp ORDER BY id) AS s FROM wt ORDER BY id",
    );
    assert_eq!(
        running.rows,
        vec![
            vec![Cell::Int(1), Cell::Int(10)],
            vec![Cell::Int(2), Cell::Int(30)],
            vec![Cell::Int(3), Cell::Int(5)],
            vec![Cell::Int(4), Cell::Int(20)],
            vec![Cell::Int(5), Cell::Int(7)],
        ]
    );
    crate::execute::spill::TEST_FORCE_SORT_SPILL_BYTES.set(None);
    assert_eq!(parent_budget.used(), 0);

    // The compiler rejects this shape before any physical operator runs.
    for prepare in [true, false] {
        crate::exec_guard::clear_physical_select_count();
        let error = session
            .execute("SELECT DISTINCT ON (grp) grp FROM wt", &[], prepare)
            .unwrap_err();
        assert_eq!((error.code, error.state), (1235, "0A000"));
        assert_eq!(crate::exec_guard::physical_select_count(), 0);
    }

    // Tight Budget must bound WindowOp with resource error 1037.
    let tight = crate::batch::lease::Budget::new(256);
    crate::execute::route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = Some(tight));
    let err = session
        .execute(
            "SELECT id, ROW_NUMBER() OVER (ORDER BY id) FROM wt",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!(err.code, 1037);

    drop(_guard);
    drop(session);
    drop(engine);
    let _ = std::fs::remove_dir_all(&path);
}

#[test]
fn single_mark_subquery_executes_and_releases_its_column_build() {
    use crate::batch::lease::Budget;
    use crate::exec_guard::{reset_stats, snapshot_stats};
    use crate::execute::route::TEST_PARENT_BUDGET;
    use crate::execute::subquery::{TEST_BUILD_ROWS, TEST_COMPARISONS, TEST_STARTS};
    use std::sync::atomic::Ordering;

    struct ParentGuard;
    impl Drop for ParentGuard {
        fn drop(&mut self) {
            TEST_PARENT_BUDGET.with(|slot| slot.replace(None));
        }
    }

    let path = std::env::temp_dir().join(format!("mors-p3c1-trace-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    for sql in [
        "CREATE TABLE build_outer(id BIGINT PRIMARY KEY,g BIGINT)",
        "INSERT INTO build_outer SELECT result,result%16 FROM generate_series(1,16384,1)",
        "CREATE VIEW build_v AS SELECT * FROM build_outer",
        "CREATE TABLE build_inner(g BIGINT PRIMARY KEY,v BIGINT)",
        "INSERT INTO build_inner SELECT result,result FROM generate_series(0,15,1)",
        "CREATE TABLE build_high(g BIGINT PRIMARY KEY,v BIGINT)",
        "INSERT INTO build_high SELECT result,result FROM generate_series(0,16383,1)",
    ] {
        exec(&mut session, sql);
    }

    let reset = || {
        reset_stats();
        TEST_STARTS.set(0);
        TEST_BUILD_ROWS.set(0);
        TEST_COMPARISONS.set(0);
    };
    let budget = Budget::new(128 * 1024 * 1024);
    TEST_PARENT_BUDGET.with(|slot| slot.replace(Some(budget.clone())));
    let _guard = ParentGuard;
    for (rows, source) in [
        (1, "build_outer"),
        (1024, "build_v"),
        (16384, "(SELECT * FROM build_outer)"),
        (16384, "build_outer"),
    ] {
        reset();
        let query = format!(
            "SELECT o.id, o.g IN (SELECT v FROM build_inner WHERE g=o.g), \
             (SELECT v FROM build_inner WHERE g=o.g) FROM {source} o WHERE o.id<={rows}"
        );
        let result = exec(&mut session, &query);
        assert_eq!(result.rows.len(), rows);
        for row in result.rows {
            let Cell::Int(id) = row[0] else {
                panic!("{row:?}")
            };
            assert_eq!(&row[1..], &[Cell::Int(1), Cell::Int(id % 16)]);
        }
        assert_eq!(TEST_STARTS.get(), 2, "{query}");
        assert_eq!(TEST_BUILD_ROWS.get(), 32, "{query}");
        assert_eq!(TEST_COMPARISONS.get(), 0, "{query}");
        let stats = snapshot_stats();
        assert_eq!(stats.physical_selects, 1, "{query}");
        assert_eq!(budget.used(), 0);
        eprintln!(
            "outer={rows} builds=2 build_rows=32 comparisons=0 peak_bytes={}",
            budget.peak()
        );
    }

    for rows in [1, 1024, 16384] {
        let query = format!(
            "SELECT o.g IN (SELECT v FROM build_inner i WHERE i.g=o.g) AS x, COUNT(*) \
             FROM build_outer o WHERE o.id<={rows} \
             GROUP BY (g) IN (SELECT (v) FROM build_inner i WHERE i.g=(o.g)) HAVING x=1 ORDER BY x"
        );
        let budget = Budget::new(128 * 1024 * 1024);
        TEST_PARENT_BUDGET.with(|slot| slot.replace(Some(budget.clone())));
        for prepare in [true, false] {
            reset();
            let reply = session.execute(&query, &[], prepare).unwrap();
            let stats = snapshot_stats();
            assert_eq!(
                stats.physical_selects,
                usize::from(!prepare),
                "prepare={prepare}: {stats:?}"
            );
            assert_eq!(TEST_STARTS.get(), usize::from(!prepare));
            assert_eq!(TEST_BUILD_ROWS.get(), if prepare { 0 } else { 16 });
            assert_eq!(TEST_COMPARISONS.get(), 0);
            assert_eq!(budget.used(), 0);
            if prepare {
                assert!(reply.rows.is_empty());
                assert_eq!(budget.peak(), 0);
            } else {
                assert_eq!(reply.rows, vec![vec![Cell::Int(1), Cell::Int(rows)]]);
            }
            eprintln!(
                "grouped outer={rows} prepare={prepare} starts={} build_rows={} peak_bytes={}",
                TEST_STARTS.get(),
                TEST_BUILD_ROWS.get(),
                budget.peak()
            );
        }
    }
    TEST_PARENT_BUDGET.with(|slot| slot.replace(Some(budget.clone())));

    reset();
    let volatile = "SELECT SLEEP(0)+(o.g IN (SELECT v FROM build_inner i WHERE i.g=o.g)) x, \
                    COUNT(*) FROM build_outer o WHERE o.id<=17 GROUP BY x HAVING x=x ORDER BY x";
    reset();
    crate::expr::TEST_SLEEP_CALLS.set(0);
    session.execute(volatile, &[], true).unwrap();
    assert_eq!(crate::expr::TEST_SLEEP_CALLS.get(), 0);
    assert_eq!(TEST_STARTS.get(), 0);
    assert_eq!(
        exec(&mut session, volatile).rows,
        vec![vec![Cell::Int(1), Cell::Int(17)]]
    );
    assert_eq!(crate::expr::TEST_SLEEP_CALLS.get(), 17);
    assert_eq!(TEST_STARTS.get(), 1);
    eprintln!("volatile key: 17 evaluations over 17 inputs, one right-side start");

    let selected = "FROM build_outer WHERE id<=257 AND g=1";
    for (projection, key, having, order, calls, value) in [
        (
            "g+SLEEP(0) AS x",
            "g+SLEEP(0)",
            "g+SLEEP(0)>0",
            "g+SLEEP(0)",
            17,
            1,
        ),
        ("SLEEP(0)+g AS x", "SLEEP(0)+g", "x>0", "1", 17, 1),
        ("g+SLEEP(0) AS x", "x", "x>0", "x", 17, 1),
        ("SLEEP(0)+g AS x", "1", "x>0", "x", 17, 1),
        // The same syntax inside COUNT reads the input, independently of
        // the group slot read by the result and the remaining clauses.
        (
            "g+SLEEP(0)+COUNT(SLEEP(0)) AS x",
            "g+SLEEP(0)",
            "g+SLEEP(0)>0",
            "1",
            34,
            18,
        ),
    ] {
        reset();
        crate::expr::TEST_SLEEP_CALLS.set(0);
        let query = format!(
            "SELECT {projection},COUNT(*) {selected} GROUP BY {key} HAVING {having} ORDER BY {order}"
        );
        let prepared = session.execute(&query, &[], true).unwrap();
        assert!(prepared.rows.is_empty(), "{query}");
        assert_eq!(crate::expr::TEST_SLEEP_CALLS.get(), 0, "{query}");
        assert_eq!(snapshot_stats().physical_selects, 0, "{query}");
        assert_eq!(
            exec(&mut session, &query).rows,
            vec![vec![Cell::Int(value), Cell::Int(17)]],
            "{query}"
        );
        assert_eq!(crate::expr::TEST_SLEEP_CALLS.get(), calls, "{query}");
        assert_eq!(snapshot_stats().physical_selects, 1, "{query}");
        eprintln!("group key: {calls} evaluations over 17 inputs: {query}");
    }
    for (projection, group, calls) in [
        ("SLEEP(0) AS x,SLEEP(0) AS y", "x", 18),
        ("g+SLEEP(0) AS x,g+SLEEP(0) AS y", "1,2", 34),
    ] {
        reset();
        crate::expr::TEST_SLEEP_CALLS.set(0);
        let query =
            format!("SELECT {projection},COUNT(*) {selected} GROUP BY {group} ORDER BY x,y");
        session.execute(&query, &[], true).unwrap();
        assert_eq!(crate::expr::TEST_SLEEP_CALLS.get(), 0, "{query}");
        let reply = exec(&mut session, &query);
        assert_eq!(reply.rows.len(), 1, "{query}");
        assert_eq!(reply.rows[0][2], Cell::Int(17), "{query}");
        assert_eq!(crate::expr::TEST_SLEEP_CALLS.get(), calls, "{query}");
        assert_eq!(snapshot_stats().physical_selects, 1, "{query}");
        eprintln!("independent calls: {calls} evaluations over 17 inputs: {query}");
    }

    exec(&mut session, "CREATE TABLE build_nullable(g BIGINT)");
    exec(
        &mut session,
        "INSERT INTO build_nullable VALUES (NULL),(1),(1)",
    );
    for key in ["g+SLEEP(0)", "SLEEP(0)+g"] {
        for grouped_by in [key, "x"] {
            reset();
            crate::expr::TEST_SLEEP_CALLS.set(0);
            let query = format!(
                "SELECT {key} AS x,COUNT(*) FROM build_nullable GROUP BY {grouped_by} ORDER BY 1"
            );
            session.execute(&query, &[], true).unwrap();
            assert_eq!(crate::expr::TEST_SLEEP_CALLS.get(), 0, "{query}");
            assert_eq!(
                exec(&mut session, &query).rows,
                vec![
                    vec![Cell::Null, Cell::Int(1)],
                    vec![Cell::Int(1), Cell::Int(2)]
                ],
                "{query}"
            );
            assert_eq!(crate::expr::TEST_SLEEP_CALLS.get(), 3, "{query}");
        }
    }
    eprintln!("nullable group keys: three evaluations over three inputs, for either operand order");

    let mixed_key =
        "SELECT g+2+SLEEP(0),COUNT(*) FROM build_nullable GROUP BY g+ABS(-2)+SLEEP(0) ORDER BY 1";
    reset();
    crate::expr::TEST_SLEEP_CALLS.set(0);
    let prepared = session.execute(mixed_key, &[], true).unwrap();
    assert!(prepared.rows.is_empty());
    assert_eq!(crate::expr::TEST_SLEEP_CALLS.get(), 0);
    assert_eq!(
        exec(&mut session, mixed_key).rows,
        vec![
            vec![Cell::Null, Cell::Int(1)],
            vec![Cell::Int(3), Cell::Int(2)]
        ],
    );
    assert_eq!(crate::expr::TEST_SLEEP_CALLS.get(), 3);
    assert_eq!(snapshot_stats().physical_selects, 1);

    exec(&mut session, "CREATE DATABASE test_alt");
    let session_key = "SELECT g+LENGTH(DATABASE()) AS x,COUNT(*) FROM `default`.build_nullable GROUP BY g+LENGTH(DATABASE()) ORDER BY 1";
    let prepared = session.execute(session_key, &[], true).unwrap();
    assert!(prepared.rows.is_empty());
    let mut other = engine.session();
    exec(&mut other, "USE test_alt");
    for (alternate, value) in [(false, 8), (true, 9), (false, 8)] {
        let current = if alternate { &mut other } else { &mut session };
        assert_eq!(
            exec(current, session_key).rows,
            vec![
                vec![Cell::Null, Cell::Int(1)],
                vec![Cell::Int(value), Cell::Int(2)]
            ]
        );
    }
    eprintln!(
        "typed constant with SLEEP: three evaluations; session-dependent keys use each session database"
    );

    reset();
    crate::expr::TEST_SLEEP_CALLS.set(0);
    let separate_scope = format!(
        "SELECT SLEEP(0) AS x,(SELECT SLEEP(0) FROM build_inner WHERE g=1) AS y,COUNT(*) {selected} GROUP BY x"
    );
    session.execute(&separate_scope, &[], true).unwrap();
    assert_eq!(crate::expr::TEST_SLEEP_CALLS.get(), 0);
    assert_eq!(
        exec(&mut session, &separate_scope).rows,
        vec![vec![Cell::Int(0), Cell::Int(0), Cell::Int(17)]]
    );
    assert_eq!(crate::expr::TEST_SLEEP_CALLS.get(), 18);
    assert_eq!(TEST_STARTS.get(), 1);
    assert_eq!(snapshot_stats().physical_selects, 1);
    eprintln!("separate scope: 17 outer key evaluations and one independently bound inner call");

    let invalid = format!("SELECT g+SLEEP(?),COUNT(*) {selected} GROUP BY g+SLEEP(?)");
    crate::expr::TEST_SLEEP_CALLS.set(0);
    let error = session.execute(&invalid, &[], true).unwrap_err();
    assert_eq!(error.code, 20302, "{error:?}");
    assert_eq!(crate::expr::TEST_SLEEP_CALLS.get(), 0);

    reset();
    let reused = "SELECT (SELECT v FROM build_inner WHERE g=1), \
                  (SELECT v FROM build_inner WHERE g=1) FROM build_outer WHERE id=1";
    assert_eq!(exec(&mut session, reused).rows, vec![vec![Cell::Int(1); 2]]);
    assert_eq!(TEST_STARTS.get(), 1);

    reset();
    let high = "SELECT g IN (SELECT v FROM build_high) FROM build_outer WHERE id<=16384";
    let result = exec(&mut session, high);
    assert!(result.rows.iter().all(|row| row == &[Cell::Int(1)]));
    assert_eq!(result.rows.len(), 16384);
    assert_eq!(TEST_STARTS.get(), 1);
    assert_eq!(TEST_BUILD_ROWS.get(), 16384);
    assert_eq!(TEST_COMPARISONS.get(), 0);

    let scalar = "SELECT (SELECT v FROM build_inner WHERE g<o.g ORDER BY g DESC LIMIT 1) \
                  FROM build_outer o WHERE id<=16";
    reset();
    let expected = exec(&mut session, scalar).rows;
    assert_eq!(TEST_STARTS.get(), 1);
    assert_eq!(TEST_BUILD_ROWS.get(), 16);
    assert_eq!(budget.used(), 0);
    reset();
    {
        assert_eq!(exec(&mut session, scalar).rows, expected);
    }
    let legacy = snapshot_stats();
    assert_eq!(legacy.physical_selects, 1, "{legacy:?}");
    assert_eq!(legacy.dependent_subquery_plans, 1, "{legacy:?}");
    assert_eq!(TEST_STARTS.get(), 1);
    assert_eq!(TEST_BUILD_ROWS.get(), 16);
    assert_eq!(budget.used(), 0);

    let nested_scalar = "SELECT o.id,(SELECT (SELECT MAX(j.v) FROM build_inner j WHERE j.g<o.g AND j.v=i.v) FROM build_inner i WHERE i.g<o.g ORDER BY i.g DESC LIMIT 1) AS x FROM build_outer o WHERE o.id<=16 ORDER BY o.id";
    let expected = exec(&mut session, nested_scalar).rows;
    reset();
    {
        assert_eq!(exec(&mut session, nested_scalar).rows, expected);
    }
    let legacy = snapshot_stats();
    assert_eq!(legacy.physical_selects, 1, "{legacy:?}");
    assert!(TEST_STARTS.get() > 1, "{legacy:?}");
    assert_eq!(budget.used(), 0);

    let aggregate = "SELECT o.id,(SELECT COUNT(*) FROM build_inner i WHERE i.g<o.g) AS x FROM build_outer o WHERE o.id<=16 ORDER BY o.id";
    let expected = exec(&mut session, aggregate).rows;
    reset();
    {
        assert_eq!(exec(&mut session, aggregate).rows, expected);
    }
    let legacy = snapshot_stats();
    assert_eq!(legacy.physical_selects, 1, "{legacy:?}");
    assert_eq!(TEST_STARTS.get(), 1, "{legacy:?}");
    assert_eq!(budget.used(), 0);

    let repeated_spool = "SELECT * FROM (SELECT 1 AS id) b WHERE id IN \
                          (SELECT * FROM (SELECT 1 AS id) c ORDER BY id)";
    let expected = exec(&mut session, repeated_spool).rows;
    crate::execute::spill::TEST_FORCE_AGG_SPILL_BYTES.set(Some(1));
    let spilled = exec(&mut session, repeated_spool).rows;
    crate::execute::spill::TEST_FORCE_AGG_SPILL_BYTES.set(None);
    let (partitions, bytes, _, _) = crate::execute::route::LAST_STATS.get();
    assert!(partitions > 0 && bytes > 0, "{partitions}, {bytes}");
    assert_eq!(spilled, expected);
    assert_eq!(spilled, vec![vec![Cell::Int(1)]]);
    assert_eq!(budget.used(), 0);
    eprintln!("spill_partitions={partitions} spill_bytes={bytes}");

    let tight = Budget::new(128 * 1024);
    TEST_PARENT_BUDGET.with(|slot| slot.replace(Some(tight.clone())));
    let err = session.execute(high, &[], false).unwrap_err();
    assert_eq!(err.code, 1037, "{err:?}");
    assert_eq!(tight.used(), 0);
    eprintln!("tight_peak_bytes={}", tight.peak());
    TEST_PARENT_BUDGET.with(|slot| slot.replace(Some(budget.clone())));

    let cancel = session.cancel.clone();
    crate::execute::route::TEST_READ_HOOK.with(|hook| {
        hook.replace(Some(Box::new(move |_| {
            cancel.store(true, Ordering::Release)
        })));
    });
    let err = session.execute(high, &[], false).unwrap_err();
    crate::execute::route::TEST_READ_HOOK.with(|hook| hook.replace(None));
    session.cancel.store(false, Ordering::Release);
    assert_eq!(err.code, 1317, "{err:?}");
    assert_eq!(budget.used(), 0);
    assert_eq!(exec(&mut session, reused).rows, vec![vec![Cell::Int(1); 2]]);

    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn correlated_quantifiers_use_physical_marks_in_both_outer_routes() {
    use crate::batch::lease::Budget;
    use crate::exec_guard::{reset_stats, snapshot_stats};
    use crate::execute::route::TEST_PARENT_BUDGET;
    use crate::execute::subquery::{TEST_BUILD_ROWS, TEST_STARTS};

    let path = std::env::temp_dir().join(format!("mors-quantified-marks-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    for sql in [
        "CREATE TABLE qo(id INT PRIMARY KEY,k INT,v INT)",
        "CREATE TABLE qi(k INT,v INT)",
        "INSERT INTO qo VALUES(1,1,4),(2,1,3),(3,2,7),(4,3,NULL),(5,NULL,4)",
        "INSERT INTO qi VALUES(1,3),(1,4),(1,NULL),(2,NULL)",
    ] {
        exec(&mut session, sql);
    }
    let query = "SELECT o.id,o.v > ANY (SELECT i.v FROM qi i WHERE i.k=o.k), \
                 o.v > ALL (SELECT i.v FROM qi i WHERE i.k=o.k), \
                 o.v < ANY (SELECT i.v FROM qi i WHERE i.k=o.k) FROM qo o ORDER BY o.id";
    let expected = vec![
        vec![Cell::Int(1), Cell::Int(1), Cell::Int(0), Cell::Null],
        vec![Cell::Int(2), Cell::Null, Cell::Int(0), Cell::Int(1)],
        vec![Cell::Int(3), Cell::Null, Cell::Null, Cell::Null],
        vec![Cell::Int(4), Cell::Int(0), Cell::Int(1), Cell::Int(0)],
        vec![Cell::Int(5), Cell::Int(0), Cell::Int(1), Cell::Int(0)],
    ];
    {
        let budget = Budget::new(16 * 1024 * 1024);
        TEST_PARENT_BUDGET.with(|slot| slot.replace(Some(budget.clone())));
        reset_stats();
        TEST_STARTS.set(0);
        TEST_BUILD_ROWS.set(0);
        let prepared = session.execute(query, &[], true).unwrap();
        assert!(prepared.rows.is_empty());
        assert_eq!(TEST_STARTS.get(), 0);
        let result = exec(&mut session, query);
        TEST_PARENT_BUDGET.with(|slot| slot.replace(None));
        assert_eq!(result.rows, expected);
        assert_eq!(budget.used(), 0);
        let stats = snapshot_stats();
        assert!(stats.subquery_probes > 0, "{stats:?}");
        assert!(TEST_STARTS.get() > 0);
        assert!(TEST_BUILD_ROWS.get() > 0);
    }
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn write_predicates_probe_bound_correlated_in() {
    use crate::exec_guard::{reset_stats, snapshot_stats};
    use crate::execute::subquery::TEST_STARTS;

    let path = std::env::temp_dir().join(format!("mors-write-bound-mark-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    let mut writer = engine.session();
    let mut reader = engine.session();
    for stmt in [
        "CREATE TABLE write_target(id INT PRIMARY KEY,k INT,v INT)",
        "INSERT INTO write_target VALUES(1,1,0),(2,2,0),(3,3,0),(4,NULL,0)",
        "CREATE TABLE write_rhs(id INT,k INT)",
        "INSERT INTO write_rhs VALUES(1,1),(2,NULL)",
        "BEGIN",
        "INSERT INTO write_rhs VALUES(3,3)",
    ] {
        exec(&mut writer, stmt);
    }
    let update =
        "UPDATE write_target d SET v=10 WHERE d.k IN (SELECT s.k FROM write_rhs s WHERE s.id=d.id)";
    let delete =
        "DELETE FROM write_target d WHERE d.k NOT IN (SELECT s.k FROM write_rhs s WHERE s.id=d.id)";
    for (query, affected) in [(update, 2), (delete, 1)] {
        reset_stats();
        TEST_STARTS.set(0);
        assert!(writer.execute(query, &[], true).unwrap().rows.is_empty());
        assert_eq!(TEST_STARTS.get(), 0);
        assert_eq!(exec(&mut writer, query).affected, affected);
        let stats = snapshot_stats();
        assert_eq!(TEST_STARTS.get(), 1, "{query}: {stats:?}");
    }
    let select = "SELECT v FROM write_target ORDER BY id";
    assert_eq!(
        exec(&mut writer, select).rows,
        vec![vec![Cell::Int(10)], vec![Cell::Int(0)], vec![Cell::Int(10)]],
    );
    let nested = "UPDATE write_target d SET v=11 WHERE d.k IN (SELECT s.k FROM write_rhs s WHERE s.id=d.id AND EXISTS(SELECT 1 FROM write_rhs j WHERE j.id=d.id AND j.k=s.k))";
    reset_stats();
    TEST_STARTS.set(0);
    assert!(writer.execute(nested, &[], true).unwrap().rows.is_empty());
    assert_eq!(TEST_STARTS.get(), 0);
    assert_eq!(exec(&mut writer, nested).affected, 2);
    let stats = snapshot_stats();
    assert_eq!(TEST_STARTS.get(), 1, "{stats:?}");
    assert_eq!(stats.dependent_subquery_plans, 1, "{stats:?}");
    assert_eq!(
        exec(&mut writer, select).rows,
        vec![vec![Cell::Int(11)], vec![Cell::Int(0)], vec![Cell::Int(11)]],
    );
    assert_eq!(exec(&mut reader, select).rows, vec![vec![Cell::Int(0)]; 4]);
    exec(&mut writer, "ROLLBACK");
    assert_eq!(exec(&mut writer, select).rows, vec![vec![Cell::Int(0)]; 4]);
    drop(reader);
    drop(writer);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn partitioned_subquery_slice_uses_one_column_build() {
    use crate::exec_guard::{reset_stats, snapshot_stats};

    let path = std::env::temp_dir().join(format!("mors-p3c2-partition-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    for stmt in [
        "CREATE TABLE po(oid INT PRIMARY KEY,k INT,t INT)",
        "CREATE TABLE pi(iid INT PRIMARY KEY,k INT,v INT)",
        "INSERT INTO po VALUES (1,1,5),(2,1,5),(3,1,9),(4,2,4),(5,3,7),(6,NULL,5),(7,4,5)",
        "INSERT INTO pi VALUES (11,1,3),(12,1,5),(13,1,5),(14,1,NULL),(15,2,8),(16,NULL,2),(17,4,NULL)",
    ] {
        exec(&mut session, stmt);
    }
    for (subquery, expected, builds) in [
        (
            "(SELECT i.iid FROM pi i WHERE i.k=o.k AND i.v IS NOT NULL ORDER BY i.v DESC,i.iid DESC LIMIT 1 OFFSET 1)",
            [Some(12), Some(12), Some(12), None, None, None, None],
            1,
        ),
        (
            "(SELECT i.iid FROM pi i WHERE i.k=o.k AND i.v IS NOT NULL ORDER BY i.v DESC,i.iid DESC LIMIT 1)",
            [Some(13), Some(13), Some(13), Some(15), None, None, None],
            1,
        ),
        (
            "(SELECT i.iid FROM pi i WHERE i.k=o.k ORDER BY i.iid LIMIT 0)",
            [None; 7],
            0,
        ),
        (
            "(SELECT i.iid FROM pi i WHERE i.k=o.k ORDER BY i.iid LIMIT 1 OFFSET 9223372036854775807)",
            [None; 7],
            1,
        ),
        (
            "o.t NOT IN (SELECT i.v FROM pi i WHERE i.k=o.k ORDER BY i.iid DESC LIMIT 1)",
            [None, None, None, Some(1), Some(1), Some(1), None],
            1,
        ),
    ] {
        reset_stats();
        crate::exec_guard::clear_physical_select_count();
        let result = exec(
            &mut session,
            &format!("SELECT o.oid,{subquery} FROM po o ORDER BY o.oid"),
        );
        let expected: Vec<_> = expected
            .into_iter()
            .enumerate()
            .map(|(pos, value)| {
                vec![
                    Cell::Int(pos as i64 + 1),
                    value.map_or(Cell::Null, Cell::Int),
                ]
            })
            .collect();
        assert_eq!(result.rows, expected, "{subquery}");
        let stats = snapshot_stats();
        assert_eq!(
            crate::exec_guard::physical_select_count(),
            1,
            "{subquery}: {stats:?}"
        );
        assert_eq!(stats.vector_subquery_builds, builds, "{subquery}");
    }
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn dependent_subquery_uses_only_the_consumed_candidate_partitions() {
    use crate::batch::lease::Budget;
    use crate::exec_guard::{reset_stats, snapshot_stats};
    use crate::execute::route::TEST_PARENT_BUDGET;
    use crate::execute::subquery::{TEST_BUILD_ROWS, TEST_CANDIDATE_ROWS, TEST_PARTITIONS};

    let path = std::env::temp_dir().join(format!("mors-p3c2-dependent-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    for statement in [
        "CREATE TABLE po(oid INT PRIMARY KEY,k INT,t INT)",
        "CREATE TABLE pi(iid INT PRIMARY KEY,k INT,v INT)",
        "INSERT INTO po VALUES (1,1,5),(2,1,5),(3,1,9),(4,2,4),(5,3,7),(6,NULL,5),(7,4,5)",
        "INSERT INTO pi VALUES (11,1,3),(12,1,5),(13,1,5),(14,1,NULL),(15,2,8),(16,NULL,2),(17,4,NULL)",
        "CREATE VIEW pvo AS SELECT * FROM po",
        "CREATE VIEW pvi AS SELECT k,v FROM pi",
        "CREATE TABLE pt_outer(id INT,t VARCHAR(8))",
        "CREATE TABLE pt_inner(v VARCHAR(8))",
        "INSERT INTO pt_outer VALUES (1,'b'),(2,NULL),(3,'z')",
        "INSERT INTO pt_inner VALUES ('a'),('b'),(NULL)",
        "CREATE TABLE pj(iid INT PRIMARY KEY)",
        "INSERT INTO pj VALUES (11),(12),(15)",
    ] {
        exec(&mut session, statement);
    }
    let budget = Budget::new(128 * 1024 * 1024);
    TEST_PARENT_BUDGET.with(|slot| slot.replace(Some(budget.clone())));
    for (outer, predicate, expected, partitions, candidates, build_rows) in [
        (
            "po",
            "(SELECT COUNT(*) FROM pi i WHERE i.v<o.t)",
            [
                Some(2),
                Some(2),
                Some(5),
                Some(2),
                Some(4),
                Some(2),
                Some(2),
            ],
            4,
            13,
            7,
        ),
        (
            "pvo",
            "(SELECT COUNT(*) FROM pi i WHERE i.k=o.k AND i.v<o.t)",
            [
                Some(1),
                Some(1),
                Some(3),
                Some(0),
                Some(0),
                Some(0),
                Some(0),
            ],
            6,
            4,
            7,
        ),
        (
            "(SELECT * FROM po)",
            "(SELECT COUNT(*) FROM pi i WHERE i.k=o.k GROUP BY i.k HAVING COUNT(*)>1)",
            [Some(4), Some(4), Some(4), None, None, None, None],
            5,
            6,
            7,
        ),
        (
            "po",
            "(SELECT COUNT(i.v)+1 FROM pi i WHERE i.k=o.k)",
            [
                Some(4),
                Some(4),
                Some(4),
                Some(2),
                Some(1),
                Some(1),
                Some(1),
            ],
            5,
            6,
            7,
        ),
        (
            "po",
            "o.t > ALL (SELECT i.v FROM pi i WHERE i.k=o.k AND i.iid<>o.oid)",
            [Some(0), Some(0), None, Some(0), Some(1), Some(1), None],
            7,
            14,
            7,
        ),
        (
            "po",
            "(SELECT i.iid FROM pi i JOIN pj j ON j.iid=i.iid WHERE i.k=o.k AND i.v<o.t ORDER BY j.iid DESC LIMIT 1)",
            [Some(11), Some(11), Some(12), None, None, None, None],
            6,
            3,
            3,
        ),
    ] {
        let query = format!("SELECT o.oid,{predicate} FROM {outer} o ORDER BY o.oid");
        reset_stats();
        TEST_BUILD_ROWS.set(0);
        TEST_CANDIDATE_ROWS.set(0);
        TEST_PARTITIONS.set(0);
        crate::exec_guard::clear_physical_select_count();
        let actual = exec(&mut session, &query);
        let expected: Vec<_> = expected
            .iter()
            .enumerate()
            .map(|(pos, value)| {
                vec![
                    Cell::Int(pos as i64 + 1),
                    value.map_or(Cell::Null, Cell::Int),
                ]
            })
            .collect();
        assert_eq!(actual.rows, expected, "{query}");
        let stats = snapshot_stats();
        assert_eq!(
            crate::exec_guard::physical_select_count(),
            1,
            "{query}: {stats:?}"
        );
        assert_eq!(stats.vector_subquery_builds, 1, "{query}");
        assert_eq!(TEST_PARTITIONS.get(), partitions, "{query}");
        assert_eq!(TEST_CANDIDATE_ROWS.get(), candidates, "{query}");
        assert_eq!(TEST_BUILD_ROWS.get(), build_rows, "{query}");
        assert_eq!(budget.used(), 0, "{query}");
    }
    for sql in [
        "CREATE TABLE pd_outer(id INT,t DECIMAL(14,3))",
        "CREATE TABLE pd_inner(v DECIMAL(12,2))",
        "INSERT INTO pd_outer VALUES (1,-1.200),(2,0.105),(2,0.105),(3,NULL)",
        "INSERT INTO pd_inner VALUES (-1.20),(0.10),(0.11),(NULL)",
    ] {
        exec(&mut session, sql);
    }
    reset_stats();
    TEST_PARTITIONS.set(0);
    let decimal = "SELECT o.id,(SELECT COUNT(*) FROM pd_inner i WHERE i.v<=o.t),(SELECT MIN(i.v) FROM pd_inner i WHERE i.v<=o.t),(SELECT MAX(i.v) FROM pd_inner i WHERE i.v<=o.t) FROM pd_outer o ORDER BY o.id";
    let row = |id, n, min: &str, max: &str| {
        vec![
            Cell::Int(id),
            Cell::Int(n),
            Cell::Decimal(min.into()),
            Cell::Decimal(max.into()),
        ]
    };
    assert_eq!(
        exec(&mut session, decimal).rows,
        vec![
            row(1, 1, "-1.20", "-1.20"),
            row(2, 2, "-1.20", "0.10"),
            row(2, 2, "-1.20", "0.10"),
            vec![Cell::Int(3), Cell::Int(0), Cell::Null, Cell::Null],
        ]
    );
    assert_eq!(snapshot_stats().vector_subquery_builds, 3);
    assert_eq!(TEST_PARTITIONS.get(), 9);
    assert_eq!(budget.used(), 0);
    let dml_probe =
        "SELECT (SELECT COUNT(*) FROM pd_inner i WHERE i.v<=o.t) FROM pd_outer o ORDER BY o.id";
    let mut observer = engine.session();
    let before = exec(&mut session, dml_probe).rows;
    exec(&mut session, "BEGIN");
    exec(&mut session, "INSERT INTO pd_inner VALUES (-2.00)");
    assert_eq!(exec(&mut session, dml_probe).rows[0], vec![Cell::Int(2)]);
    assert_eq!(exec(&mut observer, dml_probe).rows, before);
    exec(&mut session, "ROLLBACK");
    assert_eq!(exec(&mut session, dml_probe).rows, before);
    drop(observer);

    let avg = exec(
        &mut session,
        "SELECT (SELECT AVG(i.v) FROM pd_inner i WHERE i.v<=o.t) FROM pd_outer o WHERE o.id=2",
    )
    .rows;
    assert_eq!(avg.len(), 2);
    for row in avg {
        assert!(matches!(&row[0], Cell::Decimal(_)));
        assert_eq!(
            crate::expr::compare(&row[0], &Cell::Decimal("-0.55".into())).unwrap(),
            std::cmp::Ordering::Equal,
        );
    }
    reset_stats();
    TEST_PARTITIONS.set(0);
    let text_range =
        "SELECT (SELECT COUNT(*) FROM pt_inner i WHERE i.v<o.t) FROM pt_outer o ORDER BY o.id";
    assert_eq!(
        exec(&mut session, text_range).rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(0)], vec![Cell::Int(2)]],
    );
    assert_eq!(snapshot_stats().vector_subquery_builds, 1);
    assert_eq!(TEST_PARTITIONS.get(), 3);

    for (with, source) in [
        ("", "pvi"),
        ("", "(SELECT k,v FROM pi)"),
        ("WITH ci AS (SELECT k,v FROM pi) ", "ci"),
    ] {
        let query = format!(
            "{with}SELECT (SELECT COUNT(*) FROM {source} i WHERE i.k=o.k AND i.v<o.t) FROM po o ORDER BY o.oid"
        );
        reset_stats();
        assert_eq!(
            exec(&mut session, &query).rows,
            [1, 1, 3, 0, 0, 0, 0].map(|n| vec![Cell::Int(n)]).to_vec(),
            "{query}",
        );
        assert_eq!(snapshot_stats().vector_subquery_builds, 1, "{query}");
    }
    reset_stats();
    let empty = "SELECT (SELECT i.v FROM pi i WHERE i.v<o.t LIMIT 0) FROM po o ORDER BY o.oid";
    assert_eq!(exec(&mut session, empty).rows, vec![vec![Cell::Null]; 7]);
    assert_eq!(snapshot_stats().vector_subquery_builds, 0);

    let scalar = "(SELECT i.v FROM pi i WHERE i.k=o.k AND i.v<o.t)";
    let query = format!("SELECT {scalar} FROM po o WHERE o.oid=3");
    assert!(session.execute(&query, &[], true).is_ok());
    let err = session.execute(&query, &[], false).unwrap_err();
    assert_eq!(err.code, 20101);
    assert_eq!(err.state, "HY000");
    let query = format!("SELECT {scalar} FROM po o WHERE o.oid=5");
    assert_eq!(exec(&mut session, &query).rows, vec![vec![Cell::Null]]);
    assert_eq!(budget.used(), 0);
    TEST_PARENT_BUDGET.with(|slot| slot.replace(None));
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn dependent_subquery_reuses_composite_primary_prefix() {
    use crate::exec_guard::{reset_stats, snapshot_stats};
    use crate::execute::subquery::TEST_PREFIX_ROWS;
    use crate::query::PRIMARY_PREFIX_LOOKUPS;

    let path = std::env::temp_dir().join(format!("mors-p3c2-prefix-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    for stmt in [
        "CREATE TABLE dp_o(id INT PRIMARY KEY,k BIGINT,t BIGINT)",
        "INSERT INTO dp_o VALUES (1,1,4),(2,30000,1),(3,30001,1),(4,1,2)",
        "CREATE TABLE dp_i(k BIGINT,line BIGINT,v BIGINT,PRIMARY KEY(k,line))",
        "INSERT INTO dp_i SELECT result,1,result%3+1 FROM generate_series(1,30000,1)",
    ] {
        exec(&mut session, stmt);
    }
    reset_stats();
    TEST_PREFIX_ROWS.set(0);
    PRIMARY_PREFIX_LOOKUPS.set(0);
    crate::exec_guard::clear_physical_select_count();
    let query =
        "SELECT EXISTS(SELECT 1 FROM dp_i i WHERE i.k=o.k AND i.v<>o.t) FROM dp_o o ORDER BY id";
    assert_eq!(
        exec(&mut session, query).rows,
        vec![
            vec![Cell::Int(1)],
            vec![Cell::Int(0)],
            vec![Cell::Int(0)],
            vec![Cell::Int(0)]
        ],
    );
    assert_eq!(crate::exec_guard::physical_select_count(), 1);
    assert_eq!(PRIMARY_PREFIX_LOOKUPS.get(), 3);
    assert_eq!(TEST_PREFIX_ROWS.get(), 2);
    let stats = snapshot_stats();
    assert!(stats.subquery_probes > 0, "{stats:?}");
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

const DEPENDENT_BINDING_FIXTURE: [&str; 4] = [
    "CREATE TABLE po(oid INT PRIMARY KEY,k INT,t INT);",
    "CREATE TABLE pi(iid INT PRIMARY KEY,k INT,v INT);",
    "INSERT INTO po VALUES (1,1,5),(2,1,5),(3,1,9),(4,2,4),(5,3,7),(6,NULL,5),(7,4,5);",
    "INSERT INTO pi VALUES (11,1,3),(12,1,5),(13,1,5),(14,1,NULL),(15,2,8),(16,NULL,2),(17,4,NULL);",
];

#[test]
fn dependent_subquery_arithmetic_binding() {
    let path = std::env::temp_dir().join(format!("mors-dependent-a-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    for sql in DEPENDENT_BINDING_FIXTURE {
        exec(&mut session, sql);
    }
    exec(&mut session, "INSERT INTO po VALUES (8,9,2000000000);");
    exec(&mut session, "INSERT INTO pi VALUES (18,9,2000000000);");
    for (sql, want) in [
        (
            "SELECT o.oid,(SELECT i.v+o.t FROM pi i WHERE i.k=o.k LIMIT 1) AS x FROM po o WHERE o.oid=8;",
            [Some(4000000000)],
        ),
        (
            "SELECT o.oid,(SELECT i.v+i.v FROM pi i WHERE i.k=o.k LIMIT 1) AS x FROM po o WHERE o.oid=8;",
            [Some(4000000000)],
        ),
        (
            "SELECT o.oid,(SELECT i.v*o.t FROM pi i WHERE i.k=o.k LIMIT 1) AS x FROM po o WHERE o.oid=8;",
            [Some(4000000000000000000)],
        ),
        (
            "SELECT o.oid,(SELECT i.v-o.t FROM pi i WHERE i.k=o.k LIMIT 1) AS x FROM po o WHERE o.oid=8;",
            [Some(0)],
        ),
    ] {
        assert_dependent_binding(&mut session, sql, crate::types::Kind::Int, 8, &want);
    }
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn dependent_subquery_negative_subtraction_binding() {
    let path = std::env::temp_dir().join(format!("mors-dependent-a5-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    for sql in DEPENDENT_BINDING_FIXTURE {
        exec(&mut session, sql);
    }
    exec(&mut session, "INSERT INTO po VALUES (8,9,-2000000000);");
    exec(&mut session, "INSERT INTO pi VALUES (18,9,2000000000);");
    assert_dependent_binding(
        &mut session,
        "SELECT o.oid,(SELECT i.v-o.t FROM pi i WHERE i.k=o.k LIMIT 1) AS x FROM po o WHERE o.oid=8;",
        crate::types::Kind::Int,
        8,
        &[Some(4000000000)],
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn dependent_subquery_distinct_binding() {
    let path = std::env::temp_dir().join(format!("mors-dependent-b-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    for sql in DEPENDENT_BINDING_FIXTURE {
        exec(&mut session, sql);
    }
    for (sql, want) in [
        (
            "SELECT o.oid,(SELECT DISTINCT i.v FROM pi i WHERE i.k=o.k ORDER BY i.v DESC LIMIT 1 OFFSET 1) AS x FROM po o ORDER BY o.oid;",
            [Some(3), Some(3), Some(3), None, None, None, None],
        ),
        (
            "SELECT o.oid,(SELECT DISTINCT i.v FROM pi i WHERE i.k=o.k ORDER BY i.v LIMIT 1) AS x FROM po o ORDER BY o.oid;",
            [None, None, None, Some(8), None, None, None],
        ),
        (
            "SELECT o.oid,(SELECT DISTINCT i.v FROM pi i WHERE i.v<o.t ORDER BY i.v LIMIT 1) AS x FROM po o ORDER BY o.oid;",
            [
                Some(2),
                Some(2),
                Some(2),
                Some(2),
                Some(2),
                Some(2),
                Some(2),
            ],
        ),
        (
            "SELECT o.oid,(SELECT DISTINCT i.v FROM pi i WHERE i.k=o.k AND i.v<=o.t ORDER BY i.v LIMIT 1) AS x FROM po o ORDER BY o.oid;",
            [Some(3), Some(3), Some(3), None, None, None, None],
        ),
    ] {
        assert_dependent_binding(&mut session, sql, crate::types::Kind::Int32, 1, &want);
    }
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

fn assert_dependent_binding(
    session: &mut crate::engine::Session,
    sql: &str,
    kind: crate::types::Kind,
    first_id: i64,
    values: &[Option<i64>],
) {
    use crate::exec_guard::{reset_stats, snapshot_stats};
    use crate::execute::subquery::{TEST_BUILD_ROWS, TEST_STARTS};

    let expected: Vec<_> = values
        .iter()
        .enumerate()
        .map(|(pos, value)| {
            vec![
                Cell::Int(first_id + pos as i64),
                value.map_or(Cell::Null, Cell::Int),
            ]
        })
        .collect();
    for (entry, prepare) in [
        ("text", false),
        ("sql-prepare", true),
        ("sql-execute", false),
        ("binary-prepare", true),
        ("binary-execute", false),
    ] {
        reset_stats();
        TEST_STARTS.set(0);
        TEST_BUILD_ROWS.set(0);
        crate::exec_guard::clear_physical_select_count();
        let result = match entry {
            "text" => session.execute(sql, &[], false),
            "sql-prepare" => {
                session.execute(&format!("PREPARE dep_binding FROM '{sql}'"), &[], false)
            }
            "sql-execute" => session.execute("EXECUTE dep_binding", &[], false),
            "binary-prepare" => session.execute(sql, &[], true),
            "binary-execute" => session.execute_prepared(sql, &[]),
            _ => unreachable!(),
        };
        let reply = result.unwrap_or_else(|error| panic!("{entry} {sql}: {error:?}"));
        let stats = snapshot_stats();
        assert_eq!(reply.parameters, 0, "{sql}");
        if entry == "sql-prepare" {
            assert!(reply.columns.is_empty(), "{sql}");
        } else {
            assert_eq!(reply.columns.len(), 2, "{entry} {sql}");
            assert_eq!(reply.columns[0].name, "oid", "{sql}");
            assert_eq!(reply.columns[0].kind, "int32", "{sql}");
            assert_eq!(reply.columns[1].name, "x", "{sql}");
            assert_eq!(
                reply.columns[1].kind,
                crate::types::Column::new("x".into(), &kind).kind,
                "{entry} {sql}"
            );
            let schema = reply.result_schema.expect("result schema");
            assert_eq!(schema.fields[1].kind, kind, "{sql}");
            assert!(schema.fields[1].nullable, "{sql}");
        }
        assert_eq!(
            stats.dependent_subquery_plans, 1,
            "{entry} {sql}: {stats:?}"
        );
        if prepare {
            assert!(reply.rows.is_empty(), "{sql}");
            assert_eq!(stats.vector_subquery_builds, 0, "{sql}");
            assert_eq!(TEST_STARTS.get(), 0, "{sql}");
            assert_eq!(TEST_BUILD_ROWS.get(), 0, "{sql}");
        } else {
            assert_eq!(crate::exec_guard::physical_select_count(), 1, "{sql}");
            assert_eq!(stats.vector_subquery_builds, 1, "{sql}");
            assert_eq!(TEST_STARTS.get(), 1, "{entry} {sql}");
            assert_eq!(reply.rows, expected, "{sql}");
        }
    }
    exec(session, "DEALLOCATE PREPARE dep_binding");
}

#[test]
fn connected_comma_sources_use_the_physical_subquery() {
    use crate::exec_guard::{reset_stats, snapshot_stats};
    use crate::execute::subquery::{TEST_BUILD_ROWS, TEST_CANDIDATE_ROWS, TEST_STARTS};

    let path =
        std::env::temp_dir().join(format!("mors-connected-correlation-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    for statement in [
        "CREATE TABLE connected_outer(id INT PRIMARY KEY,k INT)",
        "INSERT INTO connected_outer VALUES(1,1),(2,1),(3,2),(4,99),(5,NULL)",
        "CREATE TABLE connected_exact(id INT PRIMARY KEY,k DECIMAL(10,2))",
        "INSERT INTO connected_exact VALUES(1,1.00),(2,1.00),(3,1.01),(4,99.00),(5,NULL)",
        "CREATE TABLE connected_a(k INT,b INT,v INT)",
        "INSERT INTO connected_a VALUES(1,1,20),(1,2,10),(1,3,5),(2,3,7)",
        "CREATE TABLE connected_b(id INT,c INT)",
        "INSERT INTO connected_b VALUES(1,1),(2,1),(3,2)",
        "CREATE TABLE connected_c(id INT,d INT)",
        "INSERT INTO connected_c VALUES(1,1),(2,2)",
        "CREATE TABLE connected_d(id INT,enabled INT)",
        "INSERT INTO connected_d VALUES(1,1),(2,0)",
    ] {
        exec(&mut session, statement);
    }
    for chain in [
        "connected_a a, connected_b b, connected_c c, connected_d d",
        "connected_a a CROSS JOIN connected_b b CROSS JOIN connected_c c CROSS JOIN connected_d d",
    ] {
        for (outer, candidates) in [("connected_outer", 4), ("connected_exact", 3)] {
            let query = format!(
                "SELECT o.id,(SELECT MIN(a.v) FROM {chain} WHERE a.b=b.id AND b.c=c.id AND c.d=d.id AND d.enabled=1 AND a.k=o.k) FROM {outer} o ORDER BY o.id"
            );
            reset_stats();
            TEST_BUILD_ROWS.set(0);
            TEST_STARTS.set(0);
            TEST_CANDIDATE_ROWS.set(0);
            assert_eq!(
                exec(&mut session, &query).rows,
                [
                    vec![Cell::Int(1), Cell::Int(10)],
                    vec![Cell::Int(2), Cell::Int(10)],
                    vec![Cell::Int(3), Cell::Null],
                    vec![Cell::Int(4), Cell::Null],
                    vec![Cell::Int(5), Cell::Null],
                ]
            );
            let stats = snapshot_stats();
            assert!(stats.subquery_probes > 0, "{stats:?}");
            assert_eq!(TEST_STARTS.get(), 1, "{query}");
            assert_eq!(TEST_BUILD_ROWS.get(), 4, "{query}");
            assert_eq!(TEST_CANDIDATE_ROWS.get(), candidates, "{query}");
        }
    }
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn dependent_cross_join_subquery_probes_the_unique_source() {
    use crate::exec_guard::{reset_stats, snapshot_stats};
    use crate::execute::subquery::{TEST_BUILD_ROWS, TEST_PREFIX_ROWS};

    let path =
        std::env::temp_dir().join(format!("mors-dependent-cross-join-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    for statement in [
        "CREATE TABLE cross_outer(oid INT PRIMARY KEY, k INT)",
        "INSERT INTO cross_outer VALUES(1,1),(2,1),(3,2),(4,1002),(5,NULL)",
        "CREATE TABLE cross_a(k INT PRIMARY KEY)",
        "INSERT INTO cross_a SELECT result FROM generate_series(1,1001) g",
        "CREATE TABLE cross_b(v INT)",
        "INSERT INTO cross_b SELECT result FROM generate_series(1,1001) g",
    ] {
        exec(&mut session, statement);
    }

    let query = "SELECT o.oid,(SELECT COUNT(*) FROM cross_a a CROSS JOIN cross_b b WHERE a.k=o.k) AS x FROM cross_outer o ORDER BY o.oid";
    reset_stats();
    TEST_PREFIX_ROWS.set(0);
    TEST_BUILD_ROWS.set(0);
    assert_eq!(
        exec(&mut session, query).rows,
        vec![
            vec![Cell::Int(1), Cell::Int(1001)],
            vec![Cell::Int(2), Cell::Int(1001)],
            vec![Cell::Int(3), Cell::Int(1001)],
            vec![Cell::Int(4), Cell::Int(0)],
            vec![Cell::Int(5), Cell::Int(0)],
        ],
    );
    let stats = snapshot_stats();
    assert_eq!(stats.vector_subquery_builds, 3, "{stats:?}");
    assert_eq!(TEST_PREFIX_ROWS.get(), 2);
    assert_eq!(TEST_BUILD_ROWS.get(), 2002);

    // Many distinct prefixes each produce a wide product. Keep the complete
    // result for repeated keys without retaining every intermediate product.
    let budget = crate::batch::lease::Budget::new(16 * 1024 * 1024);
    crate::execute::route::TEST_PARENT_BUDGET.with(|slot| slot.replace(Some(budget.clone())));
    TEST_PREFIX_ROWS.set(0);
    let result = session.execute(
        "SELECT (SELECT COUNT(*) FROM cross_a a CROSS JOIN cross_b b WHERE a.k=o.k) FROM cross_a o WHERE o.k<=150",
        &[], false);
    crate::execute::route::TEST_PARENT_BUDGET.with(|slot| slot.replace(None));
    assert_eq!(result.unwrap().rows, vec![vec![Cell::Int(1001)]; 150]);
    assert_eq!(TEST_PREFIX_ROWS.get(), 150);
    assert_eq!(budget.used(), 0);
    drop(session);
    drop(engine);
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn dependent_case_cardinality_uses_equal_rules_for_direct_and_expression_keys() {
    let path = std::env::temp_dir().join(format!("mors-case-cardinality-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    for statement in [
        "CREATE TABLE po(oid INT PRIMARY KEY,k INT)",
        "CREATE TABLE pi(k INT,v INT)",
        "INSERT INTO po VALUES (1,1),(2,2)",
        "INSERT INTO pi VALUES (1,8),(1,3),(1,3),(2,5)",
    ] {
        exec(&mut session, statement);
    }
    for filter in ["i.k=o.k", "i.k+1=o.k+1", "i.k=o.k AND i.k*2-1=o.k"] {
        for oid in [1, 2] {
            let query = format!(
                "SELECT CASE WHEN o.oid=99 THEN (SELECT i.v FROM pi i WHERE {filter}) ELSE 42 END AS x FROM po o WHERE o.oid={oid}"
            );
            assert!(session.execute(&query, &[], true).unwrap().rows.is_empty());
            if oid == 1 {
                let error = session.execute(&query, &[], false).unwrap_err();
                assert_eq!((error.code, error.state), (20101, "HY000"), "{query}");
            } else {
                assert_eq!(
                    exec(&mut session, &query).rows,
                    [[Cell::Int(42)]],
                    "{query}"
                );
            }
        }
    }
    for filter in [
        "i.k+9223372036854775807=o.k",
        "i.k=o.k AND i.k+9223372036854775807=o.k",
    ] {
        let statement = |branch| {
            format!(
                "SELECT CASE WHEN o.oid={branch} THEN (SELECT i.v FROM pi i WHERE {filter}) ELSE 42 END AS x FROM po o WHERE o.oid=1"
            )
        };
        assert_eq!(exec(&mut session, &statement(99)).rows, [[Cell::Int(42)]]);
        let error = session.execute(&statement(1), &[], false).unwrap_err();
        assert_eq!((error.code, error.state), (1264, "22003"));
    }
    for projection in ["i.v+9223372036854775807", "SLEEP(0)+SLEEP(0)+i.v"] {
        let statement = |branch| {
            format!(
                "SELECT CASE WHEN o.oid={branch} THEN (SELECT {projection} FROM pi i WHERE i.k=o.k) ELSE 42 END AS x FROM po o WHERE o.oid=1"
            )
        };
        crate::expr::TEST_SLEEP_CALLS.set(0);
        assert_eq!(exec(&mut session, &statement(99)).rows, [[Cell::Int(42)]]);
        assert_eq!(crate::expr::TEST_SLEEP_CALLS.get(), 0);
        let error = session.execute(&statement(1), &[], false).unwrap_err();
        assert_eq!(
            error.code,
            if projection.starts_with("SLEEP") {
                20101
            } else {
                1264
            }
        );
    }
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn dependent_subquery_expression_predicates() {
    use crate::execute::subquery::{TEST_BUILD_ROWS, TEST_CANDIDATE_ROWS, TEST_PARTITIONS};

    let path =
        std::env::temp_dir().join(format!("mors-dependent-expression-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    for sql in [
        "CREATE TABLE po(oid INT PRIMARY KEY, k INT)",
        "CREATE TABLE pi(k INT, v INT)",
        "INSERT INTO po VALUES (1,1),(2,1),(3,2),(4,3),(5,NULL)",
        "INSERT INTO pi VALUES (1,8),(1,3),(1,3),(2,5),(NULL,1)",
    ] {
        exec(&mut session, sql);
    }

    for (condition, order, values, candidates_per_execution) in [
        (
            "i.k + 0 = o.k",
            "i.v LIMIT 1",
            [Some(3), Some(3), Some(5), None, None],
            4,
        ),
        (
            "i.k + 1 = o.k",
            "i.v LIMIT 1",
            [None, None, Some(3), Some(5), None],
            4,
        ),
        (
            "i.k * 2 - 1 = o.k",
            "i.v LIMIT 1",
            [Some(3), Some(3), None, Some(5), None],
            4,
        ),
        (
            "i.k + 1 = o.k + 1",
            "i.v LIMIT 1",
            [Some(3), Some(3), Some(5), None, None],
            20,
        ),
        (
            "i.k + 1 < o.k",
            "i.v LIMIT 1",
            [None, None, None, Some(3), None],
            20,
        ),
        (
            "i.k + 0 = o.k",
            "i.v LIMIT 1 OFFSET 1",
            [Some(8), Some(8), None, None, None],
            4,
        ),
        (
            "o.k = i.k + 0",
            "1 LIMIT 1",
            [Some(3), Some(3), Some(5), None, None],
            4,
        ),
    ] {
        let sql = format!(
            "SELECT o.oid,(SELECT DISTINCT i.v FROM pi i WHERE {condition} ORDER BY {order}) AS x FROM po o ORDER BY o.oid"
        );
        TEST_PARTITIONS.set(0);
        TEST_CANDIDATE_ROWS.set(0);
        assert_dependent_binding(&mut session, &sql, crate::types::Kind::Int32, 1, &values);
        assert_eq!(TEST_BUILD_ROWS.get(), 5, "{sql}");
        // There are four dependency tuples (including NULL) for five outer rows.
        // The helper executes once on each of three entry points.
        assert_eq!(TEST_PARTITIONS.get(), 12, "{sql}");
        assert_eq!(
            TEST_CANDIDATE_ROWS.get(),
            candidates_per_execution * 3,
            "{sql}"
        );
    }
    use crate::exec_guard::{reset_stats, snapshot_stats};
    use crate::expr::TEST_SLEEP_CALLS;

    let select = "SELECT (SELECT SUM(SLEEP(0)) FROM pi i WHERE i.k + 0 = o.k";
    for (tail, expected, calls, partitions, build_rows) in [
        (
            ") FROM po o ORDER BY o.oid",
            vec![
                Cell::UInt(0),
                Cell::UInt(0),
                Cell::UInt(0),
                Cell::Null,
                Cell::Null,
            ],
            7,
            5,
            5,
        ),
        (
            " LIMIT 0) FROM po o ORDER BY o.oid",
            vec![Cell::Null; 5],
            0,
            0,
            0,
        ),
        (") FROM po o WHERE o.oid = 99", vec![], 0, 0, 0),
    ] {
        let sql = format!("{select}{tail}");
        reset_stats();
        TEST_SLEEP_CALLS.set(0);
        TEST_PARTITIONS.set(0);
        TEST_BUILD_ROWS.set(0);
        assert!(session.execute(&sql, &[], true).unwrap().rows.is_empty());
        assert_eq!(TEST_SLEEP_CALLS.get(), 0, "{sql}");
        assert_eq!(TEST_BUILD_ROWS.get(), 0, "{sql}");
        assert_eq!(
            exec(&mut session, &sql).rows,
            expected
                .into_iter()
                .map(|value| vec![value])
                .collect::<Vec<_>>(),
            "{sql}",
        );
        assert_eq!(TEST_SLEEP_CALLS.get(), calls, "{sql}");
        assert_eq!(TEST_PARTITIONS.get(), partitions, "{sql}");
        assert_eq!(TEST_BUILD_ROWS.get(), build_rows, "{sql}");
        let stats = snapshot_stats();
        assert_eq!(stats.subquery_build_rows, build_rows);
    }

    let overflow = "(SELECT i.v FROM pi i WHERE i.k+9223372036854775807=o.k LIMIT 1)";
    let guarded = format!(
        "SELECT CASE WHEN o.oid=99 THEN {overflow} ELSE 42 END AS x FROM po o WHERE o.oid=1"
    );
    reset_stats();
    assert_eq!(exec(&mut session, &guarded).rows, vec![vec![Cell::Int(42)]]);
    assert_eq!(snapshot_stats().dependent_subquery_plans, 1);
    assert_eq!(snapshot_stats().vector_subquery_builds, 0);
    let consumed = guarded.replace("o.oid=99", "o.oid=1");
    assert_eq!(
        session.execute(&consumed, &[], false).unwrap_err().code,
        1264,
    );

    let keyed = guarded.replace(
        "WHERE i.k+9223372036854775807",
        "WHERE i.k=o.k AND i.k+9223372036854775807",
    );
    reset_stats();
    assert_eq!(exec(&mut session, &keyed).rows, vec![vec![Cell::Int(42)]]);
    assert_eq!(snapshot_stats().dependent_subquery_plans, 1);
    assert_eq!(snapshot_stats().vector_subquery_builds, 0);

    let nested = "SELECT o.oid,(SELECT (SELECT COUNT(*) FROM pi j WHERE j.k=o.k AND j.v=i.v) FROM pi i WHERE i.k=o.k ORDER BY i.v LIMIT 1) AS x FROM po o ORDER BY o.oid";
    reset_stats();
    session.execute(nested, &[], true).unwrap();
    assert_eq!(snapshot_stats().vector_subquery_builds, 0);
    reset_stats();
    assert_eq!(
        exec(&mut session, nested).rows,
        vec![
            vec![Cell::Int(1), Cell::Int(2)],
            vec![Cell::Int(2), Cell::Int(2)],
            vec![Cell::Int(3), Cell::Int(1)],
            vec![Cell::Int(4), Cell::Null],
            vec![Cell::Int(5), Cell::Null],
        ],
    );
    let nested_stats = snapshot_stats();
    assert!(nested_stats.vector_subquery_builds > 0, "{nested_stats:?}");

    exec(&mut session, "CREATE TABLE empty_candidates(k INT)");
    for (inner, values) in [
        ("SELECT o.k", [Some(1), Some(1), Some(2), Some(3), None]),
        (
            "SELECT o.k FROM pi LIMIT 1",
            [Some(1), Some(1), Some(2), Some(3), None],
        ),
        ("SELECT o.k FROM empty_candidates", [None; 5]),
    ] {
        let sql = format!("SELECT o.oid,({inner}) AS x FROM po o ORDER BY o.oid");
        assert_dependent_binding(&mut session, &sql, crate::types::Kind::Int32, 1, &values);
    }
    let projection_nested =
        "SELECT o.oid,(SELECT (SELECT o.k) FROM pi LIMIT 1) AS x FROM po o ORDER BY o.oid";
    reset_stats();
    TEST_CANDIDATE_ROWS.set(0);
    assert_eq!(
        exec(&mut session, projection_nested).rows,
        vec![
            vec![Cell::Int(1), Cell::Int(1)],
            vec![Cell::Int(2), Cell::Int(1)],
            vec![Cell::Int(3), Cell::Int(2)],
            vec![Cell::Int(4), Cell::Int(3)],
            vec![Cell::Int(5), Cell::Null],
        ],
    );
    let projection_stats = snapshot_stats();
    assert!(
        projection_stats.vector_subquery_builds > 1,
        "{projection_stats:?}"
    );

    use crate::execute::subquery::TEST_CANDIDATE_LIMIT;
    let rows = TEST_CANDIDATE_ROWS.get();
    assert!(rows > 1);
    let previous_limit = TEST_CANDIDATE_LIMIT.replace(Some(rows - 1));
    let capped = session.execute(projection_nested, &[], false);
    TEST_CANDIDATE_LIMIT.set(previous_limit);
    assert!(
        capped
            .unwrap_err()
            .message
            .contains("dependent subqueries exceed candidate budget")
    );
    assert_eq!(exec(&mut session, projection_nested).rows.len(), 5);

    let multi = "SELECT (SELECT o.k FROM pi) FROM po o WHERE o.oid=1";
    session.execute(multi, &[], true).unwrap();
    reset_stats();
    assert_eq!(session.execute(multi, &[], false).unwrap_err().code, 20101);
    let multi_stats = snapshot_stats();
    assert_eq!(multi_stats.dependent_subquery_plans, 1, "{multi_stats:?}");

    let sorted_nested = "SELECT o.oid,(SELECT (SELECT j.v AS chosen FROM pi j WHERE j.k=o.k AND j.v>=i.v ORDER BY chosen DESC LIMIT 1) FROM pi i WHERE i.k=o.k ORDER BY i.v LIMIT 1) AS x FROM po o ORDER BY o.oid";
    reset_stats();
    assert_eq!(
        exec(&mut session, sorted_nested).rows,
        vec![
            vec![Cell::Int(1), Cell::Int(8)],
            vec![Cell::Int(2), Cell::Int(8)],
            vec![Cell::Int(3), Cell::Int(5)],
            vec![Cell::Int(4), Cell::Null],
            vec![Cell::Int(5), Cell::Null],
        ],
    );
    let sorted_stats = snapshot_stats();
    assert!(sorted_stats.vector_subquery_builds > 1, "{sorted_stats:?}");

    let nested_group = "SELECT o.oid,(SELECT (SELECT COUNT(*) FROM pi j WHERE j.k=o.k GROUP BY j.k HAVING COUNT(*)>1) FROM pi i WHERE i.k=o.k ORDER BY i.v LIMIT 1) AS x FROM po o ORDER BY o.oid";
    reset_stats();
    assert_eq!(
        exec(&mut session, nested_group).rows,
        vec![
            vec![Cell::Int(1), Cell::Int(3)],
            vec![Cell::Int(2), Cell::Int(3)],
            vec![Cell::Int(3), Cell::Null],
            vec![Cell::Int(4), Cell::Null],
            vec![Cell::Int(5), Cell::Null],
        ],
    );
    let group_stats = snapshot_stats();
    assert!(group_stats.vector_subquery_builds > 0, "{group_stats:?}");

    let nested_join = "SELECT o.oid,(SELECT (SELECT MAX(j.v) FROM pi j JOIN pi h ON j.k=h.k WHERE j.k=o.k AND h.v=i.v) FROM pi i WHERE i.k=o.k ORDER BY i.v LIMIT 1) AS x FROM po o ORDER BY o.oid";
    reset_stats();
    assert_eq!(
        exec(&mut session, nested_join).rows,
        vec![
            vec![Cell::Int(1), Cell::Int(8)],
            vec![Cell::Int(2), Cell::Int(8)],
            vec![Cell::Int(3), Cell::Int(5)],
            vec![Cell::Int(4), Cell::Null],
            vec![Cell::Int(5), Cell::Null],
        ],
    );
    let join_stats = snapshot_stats();
    assert!(join_stats.vector_subquery_builds > 1, "{join_stats:?}");

    let filtered_source = "SELECT o.oid,(SELECT MIN(d.v) FROM (SELECT k,v FROM pi WHERE v>=5) d WHERE d.k=o.k) AS x FROM po o ORDER BY o.oid";
    reset_stats();
    assert_eq!(
        exec(&mut session, filtered_source).rows,
        [
            vec![Cell::Int(1), Cell::Int(8)],
            vec![Cell::Int(2), Cell::Int(8)],
            vec![Cell::Int(3), Cell::Int(5)],
            vec![Cell::Int(4), Cell::Null],
            vec![Cell::Int(5), Cell::Null],
        ]
    );
    let stats = snapshot_stats();
    assert_eq!(stats.dependent_subquery_plans, 1, "{stats:?}");

    let union_source = "SELECT o.oid,(SELECT COUNT(*) FROM (SELECT k FROM pi UNION ALL SELECT k FROM pi) d WHERE d.k+0=o.k) AS x FROM po o ORDER BY o.oid";
    reset_stats();
    assert_eq!(
        exec(&mut session, union_source).rows,
        vec![
            vec![Cell::Int(1), Cell::Int(6)],
            vec![Cell::Int(2), Cell::Int(6)],
            vec![Cell::Int(3), Cell::Int(2)],
            vec![Cell::Int(4), Cell::Int(0)],
            vec![Cell::Int(5), Cell::Int(0)],
        ],
    );
    let union_stats = snapshot_stats();
    assert_eq!(union_stats.vector_subquery_builds, 1, "{union_stats:?}");

    exec(&mut session, "CREATE TABLE wildcard_keys(k INT)");
    exec(
        &mut session,
        "INSERT INTO wildcard_keys VALUES(1),(1),(2),(NULL)",
    );
    let wildcard = "SELECT o.oid,(SELECT d.* FROM wildcard_keys d WHERE d.k+0=o.k ORDER BY 1 LIMIT 1 OFFSET 1) AS x FROM po o ORDER BY o.oid";
    reset_stats();
    assert_eq!(
        exec(&mut session, wildcard).rows,
        vec![
            vec![Cell::Int(1), Cell::Int(1)],
            vec![Cell::Int(2), Cell::Int(1)],
            vec![Cell::Int(3), Cell::Null],
            vec![Cell::Int(4), Cell::Null],
            vec![Cell::Int(5), Cell::Null],
        ]
    );
    let wildcard_stats = snapshot_stats();
    assert_eq!(
        wildcard_stats.vector_subquery_builds, 1,
        "{wildcard_stats:?}"
    );

    let between = "SELECT o.oid,(SELECT MIN(i.v) FROM pi i WHERE i.k BETWEEN o.k AND o.k+1) AS x FROM po o ORDER BY o.oid";
    reset_stats();
    assert_eq!(
        exec(&mut session, between).rows,
        [
            vec![Cell::Int(1), Cell::Int(3)],
            vec![Cell::Int(2), Cell::Int(3)],
            vec![Cell::Int(3), Cell::Int(5)],
            vec![Cell::Int(4), Cell::Null],
            vec![Cell::Int(5), Cell::Null],
        ]
    );
    let stats = snapshot_stats();
    assert_eq!(stats.vector_subquery_builds, 1, "{stats:?}");

    let disjunction = "SELECT o.oid,(SELECT COUNT(*) FROM pi i WHERE i.k=o.k OR i.v=o.k) AS x FROM po o ORDER BY o.oid";
    reset_stats();
    assert_eq!(
        exec(&mut session, disjunction).rows,
        vec![
            vec![Cell::Int(1), Cell::Int(4)],
            vec![Cell::Int(2), Cell::Int(4)],
            vec![Cell::Int(3), Cell::Int(1)],
            vec![Cell::Int(4), Cell::Int(2)],
            vec![Cell::Int(5), Cell::Int(0)],
        ],
    );
    let disjunction_stats = snapshot_stats();
    assert_eq!(
        disjunction_stats.vector_subquery_builds, 1,
        "{disjunction_stats:?}"
    );

    let nested_filter = "SELECT o.oid,(SELECT COUNT(*) FROM pi i WHERE i.k=o.k AND EXISTS(SELECT 1 FROM pi j WHERE j.k=o.k AND j.v=i.v)) AS x FROM po o ORDER BY o.oid";
    reset_stats();
    assert_eq!(
        exec(&mut session, nested_filter).rows,
        vec![
            vec![Cell::Int(1), Cell::Int(3)],
            vec![Cell::Int(2), Cell::Int(3)],
            vec![Cell::Int(3), Cell::Int(1)],
            vec![Cell::Int(4), Cell::Int(0)],
            vec![Cell::Int(5), Cell::Int(0)],
        ],
    );
    let filter_stats = snapshot_stats();
    assert!(filter_stats.vector_subquery_builds > 0, "{filter_stats:?}");

    let shadowed = "SELECT o.oid,(SELECT (SELECT COUNT(*) FROM pi o WHERE o.k=i.k+1) FROM pi i WHERE i.k=o.k ORDER BY i.v LIMIT 1) AS x FROM po o ORDER BY o.oid";
    reset_stats();
    assert_eq!(
        exec(&mut session, shadowed).rows,
        vec![
            vec![Cell::Int(1), Cell::Int(1)],
            vec![Cell::Int(2), Cell::Int(1)],
            vec![Cell::Int(3), Cell::Int(0)],
            vec![Cell::Int(4), Cell::Null],
            vec![Cell::Int(5), Cell::Null],
        ],
    );
    let shadow_stats = snapshot_stats();
    assert!(shadow_stats.vector_subquery_builds > 0, "{shadow_stats:?}");

    exec(
        &mut session,
        "CREATE TABLE result_out(id INT PRIMARY KEY, x INT)",
    );
    let insert = "INSERT INTO result_out SELECT o.oid,(SELECT DISTINCT i.v FROM pi i WHERE i.k+0=o.k ORDER BY i.v LIMIT 1) FROM po o";
    reset_stats();
    session.execute(insert, &[], true).unwrap();
    assert_eq!(snapshot_stats().vector_subquery_builds, 0);
    exec(&mut session, "BEGIN");
    reset_stats();
    exec(&mut session, insert);
    assert_eq!(snapshot_stats().vector_subquery_builds, 1);
    let mut observer = engine.session();
    let select = "SELECT x FROM result_out ORDER BY id";
    assert_eq!(
        exec(&mut session, select).rows,
        vec![
            vec![Cell::Int(3)],
            vec![Cell::Int(3)],
            vec![Cell::Int(5)],
            vec![Cell::Null],
            vec![Cell::Null],
        ],
    );
    assert!(exec(&mut observer, select).rows.is_empty());
    exec(&mut session, "ROLLBACK");
    assert!(exec(&mut session, select).rows.is_empty());
    drop(observer);
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn correlated_set_rhs_subquery_uses_bound_dependencies() {
    use crate::exec_guard::{reset_stats, snapshot_stats};

    let path = std::env::temp_dir().join(format!("mors-correlated-set-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    for statement in [
        "CREATE TABLE co(id INT PRIMARY KEY,k INT)",
        "INSERT INTO co VALUES(1,1),(2,1),(3,2),(4,3),(5,NULL)",
        "CREATE TABLE ca(k INT,v INT)",
        "INSERT INTO ca VALUES(1,4),(2,8)",
        "CREATE TABLE cb(k INT,v INT)",
        "INSERT INTO cb VALUES(1,5),(1,5),(2,NULL)",
    ] {
        exec(&mut session, statement);
    }
    let query = "SELECT o.id,5 IN (SELECT a.v FROM ca a WHERE a.k=o.k UNION ALL SELECT b.v FROM cb b WHERE b.k=o.k) AS x FROM co o ORDER BY o.id";
    assert!(session.execute(query, &[], true).unwrap().rows.is_empty());
    reset_stats();
    assert_eq!(
        exec(&mut session, query).rows,
        [
            vec![Cell::Int(1), Cell::Int(1)],
            vec![Cell::Int(2), Cell::Int(1)],
            vec![Cell::Int(3), Cell::Null],
            vec![Cell::Int(4), Cell::Int(0)],
            vec![Cell::Int(5), Cell::Int(0)],
        ]
    );
    let stats = snapshot_stats();
    assert_eq!(stats.dependent_subquery_plans, 1, "{stats:?}");
    {
        reset_stats();
        assert_eq!(
            exec(&mut session, query).rows,
            [
                vec![Cell::Int(1), Cell::Int(1)],
                vec![Cell::Int(2), Cell::Int(1)],
                vec![Cell::Int(3), Cell::Null],
                vec![Cell::Int(4), Cell::Int(0)],
                vec![Cell::Int(5), Cell::Int(0)],
            ]
        );
        let stats = snapshot_stats();
        assert_eq!(stats.dependent_subquery_plans, 1, "{stats:?}");
    }
    let exists = "SELECT o.id,EXISTS(SELECT a.v FROM ca a WHERE a.k=o.k EXCEPT SELECT b.v FROM cb b WHERE b.k=o.k) FROM co o ORDER BY o.id";
    reset_stats();
    let reply = exec(&mut session, exists);
    assert_eq!(
        reply
            .rows
            .iter()
            .map(|row| row[1].clone())
            .collect::<Vec<_>>(),
        [
            Cell::Int(1),
            Cell::Int(1),
            Cell::Int(1),
            Cell::Int(0),
            Cell::Int(0)
        ]
    );
    {
        reset_stats();
        assert_eq!(exec(&mut session, exists).rows, reply.rows);
        let stats = snapshot_stats();
        assert_eq!(stats.dependent_subquery_plans, 1, "{stats:?}");
    }
    let scalar =
        "SELECT (SELECT b.v FROM cb b WHERE b.k=o.k UNION SELECT 5) FROM co o WHERE o.id=1";
    assert_eq!(exec(&mut session, scalar).rows, [[Cell::Int(5)]]);
    let duplicate = scalar.replace(" UNION ", " UNION ALL ");
    assert_eq!(
        session.execute(&duplicate, &[], false).unwrap_err().code,
        20101
    );
    let nested = "SELECT o.id,EXISTS((SELECT a.v FROM ca a WHERE a.k=o.k UNION ALL SELECT b.v FROM cb b WHERE b.k=o.k) UNION ALL SELECT 7 WHERE o.k=3) FROM co o ORDER BY o.id";
    reset_stats();
    let reply = exec(&mut session, nested);
    assert_eq!(
        reply
            .rows
            .iter()
            .map(|row| row[1].clone())
            .collect::<Vec<_>>(),
        [
            Cell::Int(1),
            Cell::Int(1),
            Cell::Int(1),
            Cell::Int(1),
            Cell::Int(0)
        ]
    );
    let derived = query.replace("FROM ca a", "FROM (SELECT k,v FROM ca) a");
    reset_stats();
    assert_eq!(
        exec(&mut session, &derived).rows,
        [
            vec![Cell::Int(1), Cell::Int(1)],
            vec![Cell::Int(2), Cell::Int(1)],
            vec![Cell::Int(3), Cell::Null],
            vec![Cell::Int(4), Cell::Int(0)],
            vec![Cell::Int(5), Cell::Int(0)],
        ]
    );
    let stats = snapshot_stats();
    assert_eq!(stats.dependent_subquery_plans, 1, "{stats:?}");
    let prepared = query.replace("a.k=o.k", "a.k=o.k AND a.v>=?");
    assert_eq!(session.execute(&prepared, &[], true).unwrap().parameters, 1);
    for threshold in [0, 9] {
        reset_stats();
        let reply = session
            .execute_prepared(&prepared, &[Cell::Int(threshold)])
            .unwrap();
        assert_eq!(reply.rows[0][1], Cell::Int(1));
        assert_eq!(reply.rows[2][1], Cell::Null);
    }
    use crate::execute::subquery::TEST_CANDIDATE_LIMIT;
    let previous = TEST_CANDIDATE_LIMIT.replace(Some(2));
    let result = session.execute(query, &[], false);
    TEST_CANDIDATE_LIMIT.set(previous);
    assert_eq!(result.unwrap_err().code, 1037);
    assert_eq!(exec(&mut session, query).rows.len(), 5);
    {
        for statement in [
            "CREATE TEMPORARY TABLE cb(k INT,v INT)",
            "INSERT INTO cb VALUES(1,7),(2,5)",
        ] {
            exec(&mut session, statement);
        }
        reset_stats();
        let local = exec(&mut session, query).rows;
        assert_eq!(
            local,
            [
                vec![Cell::Int(1), Cell::Int(0)],
                vec![Cell::Int(2), Cell::Int(0)],
                vec![Cell::Int(3), Cell::Int(1)],
                vec![Cell::Int(4), Cell::Int(0)],
                vec![Cell::Int(5), Cell::Int(0)],
            ]
        );
        let stats = snapshot_stats();
        assert!(stats.subquery_probes > 0, "{stats:?}");
        let mut reader = engine.session();
        assert_eq!(exec(&mut reader, query).rows[0][1], Cell::Int(1));
        assert_eq!(exec(&mut reader, query).rows[2][1], Cell::Null);
    }
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn dependent_subquery_exact_numeric_keys_preserve_fractional_values() {
    use crate::exec_guard::{reset_stats, snapshot_stats};

    let path =
        std::env::temp_dir().join(format!("mors-mixed-exact-subquery-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    for statement in [
        "CREATE TABLE mxo(id INT PRIMARY KEY,k BIGINT)",
        "INSERT INTO mxo VALUES(1,9007199254740993),(2,9007199254740994),(3,0),(4,NULL)",
        "CREATE TABLE mxi(k DECIMAL(20,2), v INT)",
        "INSERT INTO mxi VALUES(9007199254740993.00,5),(9007199254740993.01,1),(9007199254740994.00,9),(-0.01,1),(0,7),(NULL,1)",
    ] {
        exec(&mut session, statement);
    }
    let query = "SELECT o.id,(SELECT MIN(i.v) FROM mxi i WHERE i.k=o.k) FROM mxo o ORDER BY o.id";
    reset_stats();
    assert_eq!(
        exec(&mut session, query).rows,
        [
            vec![Cell::Int(1), Cell::Int(5)],
            vec![Cell::Int(2), Cell::Int(9)],
            vec![Cell::Int(3), Cell::Int(7)],
            vec![Cell::Int(4), Cell::Null],
        ],
    );
    let stats = snapshot_stats();
    assert_eq!(stats.dependent_subquery_plans, 1, "{stats:?}");
    let candidate_cap = &crate::execute::subquery::TEST_CANDIDATE_LIMIT;
    let previous = candidate_cap.replace(Some(1));
    let over_cap = session.execute(query, &[], false);
    candidate_cap.set(previous);
    assert_eq!(over_cap.unwrap_err().code, 1037);
    assert_eq!(exec(&mut session, query).rows.len(), 4);
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn multi_source_exists_probes_varchar_primary_prefixes() {
    use crate::exec_guard::{reset_stats, snapshot_stats};
    use crate::execute::subquery::{TEST_CANDIDATE_ROWS, TEST_PREFIX_ROWS};

    let path = std::env::temp_dir().join(format!("mors-varchar-prefix-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    for sql in [
        "CREATE TABLE vp_o(id INT PRIMARY KEY,k VARCHAR(10),v INT)",
        "INSERT INTO vp_o VALUES(1,'a',7),(2,'a',7),(3,'a',8),(4,'b',4),(5,NULL,0)",
        "CREATE TABLE vp_g(id INT PRIMARY KEY)",
        "INSERT INTO vp_g VALUES(1),(2),(3),(4),(5)",
        "CREATE TABLE vp_i(k VARCHAR(10),n INT,v INT,PRIMARY KEY(k,n))",
        "INSERT INTO vp_i VALUES('a',1,7),('a',2,NULL),('b',1,3),('ab',1,8),('A',1,8)",
    ] {
        exec(&mut session, sql);
    }
    let query = "SELECT o.id,EXISTS(SELECT 1 FROM vp_i i WHERE i.k=o.k AND i.v<>o.v)                  FROM vp_o o JOIN vp_g g ON o.id=g.id ORDER BY o.id";
    let expected: Vec<_> = [0, 0, 1, 1, 0]
        .into_iter()
        .enumerate()
        .map(|(id, mark)| vec![Cell::Int(id as i64 + 1), Cell::Int(mark)])
        .collect();
    reset_stats();
    TEST_PREFIX_ROWS.set(0);
    TEST_CANDIDATE_ROWS.set(0);
    assert!(session.execute(query, &[], true).unwrap().rows.is_empty());
    assert_eq!(TEST_PREFIX_ROWS.get(), 0);
    assert_eq!(exec(&mut session, query).rows, expected);
    let stats = snapshot_stats();
    assert!(stats.subquery_probes > 0, "{stats:?}");
    assert_eq!(TEST_PREFIX_ROWS.get(), 3);
    assert!(TEST_CANDIDATE_ROWS.get() <= 5);
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn joined_exists_uses_physical_candidates_in_both_outer_routes() {
    use crate::exec_guard::{reset_stats, snapshot_stats};
    use crate::execute::subquery::{TEST_BUILD_ROWS, TEST_STARTS};

    let path = std::env::temp_dir().join(format!("mors-joined-exists-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    for sql in [
        "CREATE TABLE je_o(id INT PRIMARY KEY,k INT)",
        "INSERT INTO je_o VALUES(1,1),(2,1),(3,2),(4,3),(5,NULL)",
        "CREATE TABLE je_a(k INT,b INT)",
        "INSERT INTO je_a VALUES(1,1),(1,1),(2,2),(3,NULL)",
        "CREATE TABLE je_b(id INT PRIMARY KEY)",
        "INSERT INTO je_b VALUES(1)",
    ] {
        exec(&mut session, sql);
    }
    let query = "SELECT o.id,EXISTS(SELECT 1 FROM je_a a JOIN je_b b ON a.b=b.id WHERE a.k=o.k)                  FROM je_o o ORDER BY o.id";
    let expected: Vec<_> = [1, 1, 0, 0, 0]
        .into_iter()
        .enumerate()
        .map(|(id, mark)| vec![Cell::Int(id as i64 + 1), Cell::Int(mark)])
        .collect();
    {
        reset_stats();
        TEST_STARTS.set(0);
        TEST_BUILD_ROWS.set(0);
        assert!(session.execute(query, &[], true).unwrap().rows.is_empty());
        assert_eq!(TEST_STARTS.get(), 0);
        assert_eq!(exec(&mut session, query).rows, expected);
        let stats = snapshot_stats();
        assert!(stats.subquery_probes > 0, "{stats:?}");
        assert_eq!(TEST_STARTS.get(), 1);
        assert_eq!(TEST_BUILD_ROWS.get(), 2);
    }
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn correlated_set_branches_with_local_join_use_bound_dependencies() {
    use crate::exec_guard::{reset_stats, snapshot_stats};

    let path =
        std::env::temp_dir().join(format!("mors-correlated-join-set-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    for sql in [
        "CREATE TABLE cjs_o(id INT PRIMARY KEY,k INT)",
        "INSERT INTO cjs_o VALUES(1,1),(2,1),(3,2),(4,3),(5,NULL)",
        "CREATE TABLE cjs_a(k INT,b INT,v INT)",
        "INSERT INTO cjs_a VALUES(1,1,8),(1,2,4),(1,3,3),(2,1,5)",
        "CREATE TABLE cjs_b(id INT PRIMARY KEY)",
        "INSERT INTO cjs_b VALUES(1),(2)",
        "CREATE TABLE cjs_c(k INT,v INT)",
        "INSERT INTO cjs_c VALUES(1,4),(2,NULL)",
    ] {
        exec(&mut session, sql);
    }
    let query = "SELECT o.id, (SELECT a.v FROM cjs_a a JOIN cjs_b b ON a.b=b.id WHERE a.k=o.k                  UNION ALL SELECT c.v FROM cjs_c c WHERE c.k=o.k ORDER BY v LIMIT 1 OFFSET 1)                  FROM cjs_o o ORDER BY o.id";
    let expected = [
        vec![Cell::Int(1), Cell::Int(4)],
        vec![Cell::Int(2), Cell::Int(4)],
        vec![Cell::Int(3), Cell::Int(5)],
        vec![Cell::Int(4), Cell::Null],
        vec![Cell::Int(5), Cell::Null],
    ];
    assert!(session.execute(query, &[], true).unwrap().rows.is_empty());
    reset_stats();
    assert_eq!(exec(&mut session, query).rows, expected);
    let stats = snapshot_stats();
    assert_eq!(stats.dependent_subquery_plans, 1, "{stats:?}");
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn joined_row_membership_uses_physical_candidates_in_both_outer_routes() {
    use crate::exec_guard::{reset_stats, snapshot_stats};
    use crate::execute::subquery::{TEST_BUILD_ROWS, TEST_STARTS};

    let path = std::env::temp_dir().join(format!("mors-joined-in-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    for sql in [
        "CREATE TABLE ji_o(id INT PRIMARY KEY,k INT,x INT,y INT)",
        "INSERT INTO ji_o VALUES(1,1,5,10),(2,1,5,20),(3,1,7,NULL),(4,3,NULL,NULL),(5,NULL,5,10)",
        "CREATE TABLE ji_a(k INT,b INT,x INT)",
        "INSERT INTO ji_a VALUES(1,1,5),(1,1,5),(1,2,5),(2,3,7),(3,NULL,5)",
        "CREATE TABLE ji_b(id INT PRIMARY KEY,y INT)",
        "INSERT INTO ji_b VALUES(1,10),(2,NULL),(3,20)",
    ] {
        exec(&mut session, sql);
    }
    let query = "SELECT o.id,(o.x,o.y) IN                  (SELECT a.x,b.y FROM ji_a a JOIN ji_b b ON a.b=b.id WHERE a.k=o.k)                  FROM ji_o o ORDER BY o.id";
    let expected: Vec<_> = [
        Cell::Int(1),
        Cell::Null,
        Cell::Int(0),
        Cell::Int(0),
        Cell::Int(0),
    ]
    .into_iter()
    .enumerate()
    .map(|(id, mark)| vec![Cell::Int(id as i64 + 1), mark])
    .collect();
    {
        reset_stats();
        TEST_STARTS.set(0);
        TEST_BUILD_ROWS.set(0);
        assert!(session.execute(query, &[], true).unwrap().rows.is_empty());
        assert_eq!(TEST_STARTS.get(), 0);
        assert_eq!(exec(&mut session, query).rows, expected);
        let stats = snapshot_stats();
        assert!(stats.subquery_probes > 0, "{stats:?}");
        assert_eq!(TEST_STARTS.get(), 1);
        assert_eq!(TEST_BUILD_ROWS.get(), 4);
    }
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn integer_exists_index_paths_and_release() {
    use crate::batch::lease::Budget;
    use crate::execute::{
        route::TEST_PARENT_BUDGET,
        subquery::{
            TEST_BUILD_ROWS, TEST_CANCEL_EXISTS, TEST_EXISTS_KEYS, TEST_EXISTS_PROBES,
            TEST_GROUP_ROWS,
        },
    };
    use std::sync::atomic::Ordering;
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            TEST_PARENT_BUDGET.with(|s| s.replace(None));
            TEST_CANCEL_EXISTS.set(false);
        }
    }
    let _guard = Reset;
    let path = std::env::temp_dir().join(format!("mors-exists-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut s = engine.session();
    for stmt in [
        "CREATE TABLE src(id INT, k BIGINT, t VARCHAR(8))",
        "CREATE TABLE hits(k BIGINT UNSIGNED,v INT,t VARCHAR(8))",
        "INSERT INTO src VALUES (1,7,'a'),(2,7,'a'),(3,NULL,NULL),(4,-1,'b'),(5,8,'c')",
        "INSERT INTO hits VALUES (7,1,'a'),(7,2,'a'),(NULL,1,NULL),(8,0,'c'),(18446744073709551615,1,'z')",
    ] {
        exec(&mut s, stmt);
    }
    let budget = Budget::new(64 << 20);
    TEST_PARENT_BUDGET.with(|slot| slot.replace(Some(budget.clone())));
    let reset = || {
        TEST_GROUP_ROWS.set(0);
        TEST_EXISTS_KEYS.set(0);
        TEST_EXISTS_PROBES.set(0);
        TEST_BUILD_ROWS.set(0);
    };
    let sql = |op: &str, filter: &str| {
        format!(
            "SELECT id FROM src o WHERE {op} EXISTS (SELECT 1 FROM hits i WHERE {filter}) ORDER BY id"
        )
    };
    let positive = sql("", "i.k=o.k AND i.v>0");
    for (q, ids) in [
        (&positive, vec![1, 2]),
        (&sql("NOT", "o.k=i.k AND i.v>0"), vec![3, 4, 5]),
    ] {
        reset();
        assert_eq!(
            exec(&mut s, q).rows,
            ids.into_iter()
                .map(|id| vec![Cell::Int(id)])
                .collect::<Vec<_>>()
        );
        eprintln!(
            "keys={} probes={} grouped={} input={}",
            TEST_EXISTS_KEYS.get(),
            TEST_EXISTS_PROBES.get(),
            TEST_GROUP_ROWS.get(),
            TEST_BUILD_ROWS.get()
        );
        assert_eq!(
            (
                TEST_EXISTS_KEYS.get(),
                TEST_EXISTS_PROBES.get(),
                TEST_GROUP_ROWS.get(),
                TEST_BUILD_ROWS.get()
            ),
            (2, 4, 0, 4)
        );
        assert_eq!(budget.used(), 0);
    }
    for (filter, ids) in [
        ("i.k=o.k AND i.t=o.t", vec![1, 2, 5]),
        ("i.t=o.t", vec![1, 2, 5]),
        ("i.k=o.k LIMIT 1 OFFSET 1", vec![1, 2]),
        ("i.k=o.k AND i.v>o.id", vec![1]),
        ("i.v=0", vec![1, 2, 3, 4, 5]),
    ] {
        reset();
        assert_eq!(
            exec(&mut s, &sql("", filter)).rows,
            ids.into_iter()
                .map(|id| vec![Cell::Int(id)])
                .collect::<Vec<_>>(),
            "{filter}"
        );
        assert_eq!(
            (TEST_EXISTS_KEYS.get(), TEST_EXISTS_PROBES.get()),
            (0, 0),
            "{filter}"
        );
        assert!(TEST_GROUP_ROWS.get() > 0, "{filter}");
        assert_eq!(budget.used(), 0);
    }
    reset();
    assert!(
        exec(
            &mut s,
            "SELECT id FROM src o WHERE o.k IS NULL AND EXISTS (SELECT 1 FROM hits i WHERE i.k=o.k)"
        )
        .rows
        .is_empty()
    );
    assert_eq!(TEST_BUILD_ROWS.get(), 0);
    TEST_CANCEL_EXISTS.set(true);
    let err = s.execute(&positive, &[], false).unwrap_err();
    s.cancel.store(false, Ordering::Release);
    assert_eq!(err.code, 1317);
    assert_eq!(TEST_EXISTS_KEYS.get(), 1);
    assert_eq!(budget.used(), 0);
    assert_eq!(exec(&mut s, &positive).rows.len(), 2);
    assert_eq!(budget.used(), 0);
    drop(s);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn row_quantifiers_use_bounded_physical_marks() {
    use crate::batch::lease::Budget;
    use crate::exec_guard::{reset_stats, snapshot_stats};
    use crate::execute::route::{TEST_PARENT_BUDGET, TEST_READ_HOOK};
    use crate::execute::subquery::{TEST_COMPARISONS, TEST_STARTS};
    use std::sync::atomic::Ordering;

    let path = std::env::temp_dir().join(format!("mors-row-quantifiers-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    for sql in [
        "CREATE TABLE rq_outer(id INT PRIMARY KEY,a INT,b INT)",
        "CREATE TABLE rq_inner(id INT,a INT,b INT)",
        "INSERT INTO rq_outer VALUES (1,4,0),(2,2,3),(3,NULL,4),(4,1,0)",
        "INSERT INTO rq_inner VALUES (1,3,NULL),(1,3,NULL),(2,2,3),(3,0,4)",
    ] {
        exec(&mut session, sql);
    }
    let query = "SELECT o.id,(o.a,o.b) > ANY                  (SELECT i.a,i.b FROM rq_inner i WHERE i.id=o.id) AS v                  FROM rq_outer o ORDER BY o.id";
    let expected = vec![
        vec![Cell::Int(1), Cell::Int(1)],
        vec![Cell::Int(2), Cell::Int(0)],
        vec![Cell::Int(3), Cell::Null],
        vec![Cell::Int(4), Cell::Int(0)],
    ];
    let budget = Budget::new(16 * 1024 * 1024);
    TEST_PARENT_BUDGET.with(|slot| slot.replace(Some(budget.clone())));
    reset_stats();
    TEST_COMPARISONS.set(0);
    TEST_STARTS.set(0);
    assert!(session.execute(query, &[], true).unwrap().rows.is_empty());
    assert_eq!(TEST_STARTS.get(), 0);
    assert_eq!(exec(&mut session, query).rows, expected);
    let stats = snapshot_stats();
    assert!(stats.subquery_probes >= 4, "{stats:?}");
    assert_eq!(TEST_COMPARISONS.get(), 3);
    assert!(TEST_STARTS.get() > 0);
    assert_eq!(budget.used(), 0);

    let tight = Budget::new(1);
    TEST_PARENT_BUDGET.with(|slot| slot.replace(Some(tight.clone())));
    assert_eq!(session.execute(query, &[], false).unwrap_err().code, 1037);
    assert_eq!(tight.used(), 0);
    TEST_PARENT_BUDGET.with(|slot| slot.replace(Some(budget.clone())));
    let cancel = session.cancel.clone();
    TEST_READ_HOOK.with(|hook| {
        hook.replace(Some(Box::new(move |_| {
            cancel.store(true, Ordering::Release)
        })));
    });
    assert_eq!(session.execute(query, &[], false).unwrap_err().code, 1317);
    TEST_READ_HOOK.with(|hook| hook.replace(None));
    session.cancel.store(false, Ordering::Release);
    assert_eq!(budget.used(), 0);
    assert_eq!(exec(&mut session, query).rows, expected);
    assert_eq!(budget.used(), 0);

    TEST_PARENT_BUDGET.with(|slot| slot.replace(None));
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn write_exists_uses_physical_probes_and_releases_resources() {
    use crate::batch::lease::Budget;
    use crate::exec_guard::{reset_stats, snapshot_stats};
    use crate::execute::{route::TEST_PARENT_BUDGET, subquery::TEST_CANCEL_EXISTS};
    use std::sync::atomic::Ordering;

    let path = std::env::temp_dir().join(format!("mors-write-exists-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    for sql in [
        "CREATE TABLE target(id INT PRIMARY KEY, k INT, v INT)",
        "CREATE TABLE source(k INT)",
        "INSERT INTO target VALUES(1,10,0),(2,20,0),(3,NULL,0)",
        "INSERT INTO source VALUES(10),(10),(NULL)",
    ] {
        exec(&mut session, sql);
    }

    // A plain write goes through the same DML entry without physical probes.
    reset_stats();
    assert_eq!(
        exec(&mut session, "UPDATE target SET v=1 WHERE id=1").affected,
        1
    );
    assert_eq!(snapshot_stats().subquery_probes, 0);
    assert_eq!(snapshot_stats().vector_subquery_builds, 0);

    let budget = Budget::new(16 * 1024 * 1024);
    let previous = TEST_PARENT_BUDGET.with(|slot| slot.replace(Some(budget.clone())));
    reset_stats();
    assert_eq!(
        exec(
            &mut session,
            "UPDATE target t SET v=2 WHERE EXISTS(SELECT NULL FROM source s WHERE s.k=t.k)"
        )
        .affected,
        1
    );
    let correlated = snapshot_stats();
    assert_eq!(correlated.subquery_probes, 3, "{correlated:?}");
    assert_eq!(correlated.vector_subquery_builds, 1, "{correlated:?}");
    assert_eq!(correlated.subquery_build_rows, 3, "{correlated:?}");
    assert!(budget.peak() > 0);
    assert_eq!(budget.used(), 0);

    reset_stats();
    assert_eq!(
        exec(
            &mut session,
            "UPDATE target SET v=3 WHERE EXISTS(SELECT NULL FROM source)"
        )
        .affected,
        3
    );
    let independent = snapshot_stats();
    assert_eq!(independent.subquery_probes, 3, "{independent:?}");
    assert_eq!(independent.vector_subquery_builds, 1, "{independent:?}");
    assert_eq!(independent.subquery_build_rows, 1, "{independent:?}");
    assert_eq!(budget.used(), 0);

    let delete = "DELETE FROM target AS t WHERE NOT EXISTS(SELECT 1 FROM source s WHERE s.k=t.k)";
    let cancel = session.cancel.clone();
    TEST_CANCEL_EXISTS.set(true);
    reset_stats();
    let error = session.execute(delete, &[], false).unwrap_err();
    assert_eq!(error.code, 1317, "{error:?}");
    assert_eq!(snapshot_stats().vector_subquery_builds, 1);
    assert_eq!(budget.used(), 0);
    cancel.store(false, Ordering::Release);

    let tight = Budget::new(1);
    TEST_PARENT_BUDGET.with(|slot| slot.replace(Some(tight.clone())));
    let error = session.execute(delete, &[], false).unwrap_err();
    assert_eq!(error.code, 1037, "{error:?}");
    assert_eq!(tight.used(), 0);
    TEST_PARENT_BUDGET.with(|slot| slot.replace(previous));

    let rows = session
        .execute("SELECT v FROM target ORDER BY id", &[], false)
        .unwrap()
        .rows;
    assert_eq!(rows, vec![vec![Cell::Int(3)]; 3]);
    assert_eq!(session.execute(delete, &[], false).unwrap().affected, 2);
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn correlated_inner_join_catalog_candidates_build_once_and_release() {
    use crate::batch::lease::Budget;
    use crate::exec_guard::{reset_stats, snapshot_stats};
    use crate::execute::route::{TEST_CANDIDATE_READ_HOOK, TEST_PARENT_BUDGET};
    use std::sync::atomic::Ordering;

    let path = std::env::temp_dir().join(format!("mors-catalog-candidates-{}", std::process::id()));
    let engine = Engine::open(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    for statement in [
        "CREATE DATABASE other",
        "CREATE TABLE default.same_name(id INT)",
        "CREATE VIEW other.same_name AS SELECT id FROM default.same_name",
        "CREATE TABLE databases(id INT, db VARCHAR(32), config INT, source VARCHAR(16))",
        "INSERT INTO databases VALUES(1,'default',0,'local'),(2,'other',0,'local'),(3,'other',NULL,'local')",
        "CREATE TABLE requests(id INT PRIMARY KEY, db INT, relation_name VARCHAR(32))",
        "INSERT INTO requests VALUES(1,1,'same_name'),(2,2,'same_name'),(3,2,'same_name'),(4,2,NULL),(5,3,'same_name')",
        "CREATE TABLE repeats(id INT PRIMARY KEY, db INT, relation_name VARCHAR(32))",
        "INSERT INTO repeats SELECT result,2,'same_name' FROM generate_series(1,256)",
        "CREATE TABLE physical_tables AS SELECT table_schema,table_name,table_type FROM information_schema.tables",
        "CREATE TABLE physical_databases AS SELECT datname,account_id FROM mo_catalog.mo_database",
    ] {
        exec(&mut session, statement);
    }

    let rhs = "FROM databases d JOIN mo_catalog.mo_database m ON m.datname=d.db         AND m.account_id=current_account_id() AND d.config=0 AND d.source='local'         AND d.db NOT IN ('unused','hidden')         JOIN information_schema.tables x ON x.table_schema=m.datname         WHERE x.table_name=r.relation_name AND d.id=r.db";
    let scalar =
        format!("SELECT r.id,(SELECT x.table_type {rhs}) AS kind FROM requests r ORDER BY r.id");
    let exists = format!("SELECT r.id FROM requests r WHERE EXISTS(SELECT 1 {rhs}) ORDER BY r.id");
    let local_join = rhs.split_once(" WHERE ").unwrap().0;
    let count = exec(&mut session, &format!("SELECT COUNT(*) {local_join}"));
    let Cell::Int(candidate_rows) = count.rows[0][0] else {
        panic!("candidate count: {:?}", count.rows);
    };
    let candidate_rows = usize::try_from(candidate_rows).unwrap();
    assert!(candidate_rows >= 2);
    let budget = Budget::new(16 * 1024 * 1024);
    let previous = TEST_PARENT_BUDGET.with(|slot| slot.replace(Some(budget.clone())));
    assert_prepared_parity(&mut session, &scalar);
    let expected = vec![
        vec![Cell::Int(1), Cell::Text("BASE TABLE".into())],
        vec![Cell::Int(2), Cell::Text("VIEW".into())],
        vec![Cell::Int(3), Cell::Text("VIEW".into())],
        vec![Cell::Int(4), Cell::Null],
        vec![Cell::Int(5), Cell::Null],
    ];
    for source in [&scalar, &exists] {
        let ordinary = source
            .replace("mo_catalog.mo_database", "physical_databases")
            .replace("information_schema.tables", "physical_tables");
        let control = exec(&mut session, &ordinary);
        reset_stats();
        let actual = exec(&mut session, source);
        assert_eq!(actual.rows, control.rows, "{source}");
        assert_eq!(
            serde_json::to_value(actual.columns).unwrap(),
            serde_json::to_value(control.columns).unwrap()
        );
        assert_eq!(
            actual.rows,
            if source == &scalar {
                expected.clone()
            } else {
                (1..=3).map(|i| vec![Cell::Int(i)]).collect()
            }
        );
        let stats = snapshot_stats();
        eprintln!("{source}: {stats:?}");
        assert_eq!(stats.dependent_subquery_plans, 1, "{stats:?}");
        assert_eq!(stats.vector_subquery_builds, 1, "{stats:?}");
        assert_eq!(stats.subquery_build_rows, candidate_rows, "{stats:?}");
        assert_eq!(stats.physical_selects, 1, "{stats:?}");
        assert_eq!(budget.used(), 0);
    }
    reset_stats();
    let repeated = scalar.replace("FROM requests r", "FROM repeats r");
    assert_eq!(exec(&mut session, &repeated).rows.len(), 256);
    let stats = snapshot_stats();
    eprintln!("256 outer rows: {stats:?}");
    assert_eq!(stats.vector_subquery_builds, 1, "{stats:?}");
    assert_eq!(stats.subquery_build_rows, candidate_rows, "{stats:?}");
    assert_eq!(stats.subquery_probes, 256, "{stats:?}");

    // NULL in a negated list rejects even records whose names differ from the
    // other list element. An empty outer scan never needs to build candidates.
    let null_list = scalar.replace("'unused','hidden'", "'unused',NULL");
    assert!(
        exec(&mut session, &null_list)
            .rows
            .iter()
            .all(|row| row[1] == Cell::Null)
    );
    reset_stats();
    let empty = scalar.replace("ORDER BY r.id", "WHERE r.id=0 ORDER BY r.id");
    assert!(exec(&mut session, &empty).rows.is_empty());
    assert_eq!(snapshot_stats().vector_subquery_builds, 0);

    let cancel = session.cancel.clone();
    TEST_CANDIDATE_READ_HOOK.with(|hook| {
        hook.replace(Some(Box::new(move || {
            cancel.store(true, Ordering::Release)
        })));
    });
    reset_stats();
    let cancelled = session.execute(&scalar, &[], false);
    TEST_CANDIDATE_READ_HOOK.with(|hook| hook.replace(None));
    session.cancel.store(false, Ordering::Release);
    assert_eq!(cancelled.unwrap_err().code, 1317);
    assert_eq!(snapshot_stats().vector_subquery_builds, 1);
    assert_eq!(budget.used(), 0);

    let tight = Budget::new(1);
    TEST_PARENT_BUDGET.with(|slot| slot.replace(Some(tight.clone())));
    assert_eq!(session.execute(&exists, &[], false).unwrap_err().code, 1037);
    assert_eq!(tight.used(), 0);
    TEST_PARENT_BUDGET.with(|slot| slot.replace(Some(budget.clone())));

    // Exhaust the remaining allowance after a candidate batch has reserved its
    // memory. Failure while consuming it must release all query reservations.
    let held = std::rc::Rc::new(std::cell::RefCell::new(None));
    let reservation = held.clone();
    let hook_budget = budget.clone();
    TEST_CANDIDATE_READ_HOOK.with(|hook| {
        hook.replace(Some(Box::new(move || {
            if reservation.borrow().is_none() {
                reservation.replace(Some(hook_budget.reserve(hook_budget.remaining()).unwrap()));
            }
        })));
    });
    reset_stats();
    let exhausted = session.execute(&scalar, &[], false);
    TEST_CANDIDATE_READ_HOOK.with(|hook| hook.replace(None));
    drop(
        held.take()
            .expect("candidate batch acquired its reservation"),
    );
    assert_eq!(exhausted.unwrap_err().code, 1037);
    assert_eq!(snapshot_stats().vector_subquery_builds, 1);
    assert_eq!(budget.used(), 0);

    exec(
        &mut session,
        "INSERT INTO databases VALUES(2,'other',0,'local')",
    );
    let duplicate = session.execute(&scalar, &[], false).unwrap_err();
    assert_eq!((duplicate.code, duplicate.state), (20101, "HY000"));
    assert!(
        duplicate
            .message
            .contains("scalar subquery returns more than 1 row")
    );
    assert_eq!(budget.used(), 0);
    assert_eq!(exec(&mut session, &exists).rows.len(), 3);

    for rejected in [
        scalar.replace("d.config=0", "CAST(d.source AS SIGNED)=0"),
        scalar.replace("d.config=0", "rand()<0.5"),
        scalar.replace(" JOIN mo_catalog", " LEFT JOIN mo_catalog"),
        scalar.replace("x.table_type", "x.auto_increment"),
        scalar.replace(
            "mo_catalog.mo_database m",
            "(SELECT datname, account_id FROM mo_catalog.mo_database LIMIT 5) m",
        ),
        format!(
            "SELECT r.id,(SELECT x.table_type {rhs} ORDER BY (SELECT r.id) LIMIT 1) FROM requests r"
        ),
        format!("SELECT r.id FROM requests r WHERE r.relation_name IN (SELECT x.table_name {rhs})"),
    ] {
        assert_eq!(
            session.execute(&rejected, &[], false).unwrap_err().code,
            1235,
            "{rejected}"
        );
    }
    TEST_PARENT_BUDGET.with(|slot| slot.replace(previous));

    drop((session, engine));
    std::fs::remove_dir_all(path).unwrap();
}
