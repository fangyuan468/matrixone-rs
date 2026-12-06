#[test]
fn historical_sql_count_many_hot_rows_after_drop() {
    use crate::engine::Engine;
    use crate::storage::{View, column_catalog};
    use crate::types::Cell;

    let path = std::env::temp_dir().join(format!(
        "mors-historical-hot-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = Engine::open_column_candidate(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    session.execute("CREATE TABLE sample(id INT PRIMARY KEY, a INT, b INT, c INT, d INT, e INT, f INT, g INT, h INT, i INT, j INT, k INT, flag VARCHAR(4), status VARCHAR(4), ship VARCHAR(16), note VARCHAR(64))", &[], false).unwrap();
    for start in (0..6005).step_by(100) {
        let values = (start..(start + 100).min(6005))
            .map(|i| format!("({i},1,2,3,4,5,6,7,8,9,10,11,'N','O','1996-01-02','synthetic lineitem comment')"))
            .collect::<Vec<_>>()
            .join(",");
        session
            .execute(&format!("INSERT INTO sample VALUES {values}"), &[], false)
            .unwrap();
    }
    let snapshot = engine.test_db().begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let access = view.column_access();
    let schema = view.schema("default.sample").unwrap();
    assert_eq!(
        column_catalog::catalog_snapshot(&snapshot, 0, schema.id.unwrap())
            .unwrap()
            .block_count,
        0
    );
    drop(access);
    drop(snapshot);
    session
        .execute("CREATE SNAPSHOT kept FOR TABLE default sample", &[], false)
        .unwrap();
    session.execute("DROP TABLE sample", &[], false).unwrap();
    assert_eq!(
        session
            .execute("SELECT COUNT(*) FROM sample {snapshot='kept'}", &[], false)
            .unwrap()
            .rows,
        vec![vec![Cell::Int(6005)]]
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn prefix_late_projection_preserves_visible_batch_boundary() {
    use crate::engine::Engine;
    use crate::storage::column_layout::{SealBudget, try_auto_seal_table};
    use crate::storage::{View, column_catalog, column_mvcc};
    use crate::types::Cell;
    use std::sync::atomic::AtomicBool;

    let path = std::env::temp_dir().join(format!(
        "mors-prefix-boundary-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = Engine::open_column_candidate(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    session
        .execute(
            "CREATE TABLE sample(a INT, b INT, payload TEXT, PRIMARY KEY(a,b))",
            &[],
            false,
        )
        .unwrap();
    for start in (0..1023).step_by(128) {
        let values = (start..(start + 128).min(1023))
            .map(|i| format!("(1,{i},'x')"))
            .collect::<Vec<_>>()
            .join(",");
        session
            .execute(&format!("INSERT INTO sample VALUES {values}"), &[], false)
            .unwrap();
    }
    let wide = "x".repeat(2 * 1024 * 1024);
    for i in 1023..1025 {
        session
            .execute(
                &format!("INSERT INTO sample VALUES (2,{i},'{wide}')"),
                &[],
                false,
            )
            .unwrap();
    }
    drop(session);
    let db = engine.test_db();
    let snapshot = db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let access = view.column_access();
    let schema = view.schema("default.sample").unwrap();
    drop(access);
    drop(snapshot);
    assert!(matches!(
        try_auto_seal_table(
            db,
            0,
            schema.id.unwrap(),
            &schema.primary,
            1025,
            16 * 1024 * 1024,
            SealBudget {
                max_rows: 1025,
                max_bytes: 16 * 1024 * 1024,
                max_blocks: 1
            }
        )
        .unwrap(),
        Some(column_mvcc::CommitOutcome::Committed(_))
    ));
    let snapshot = db.begin_read().unwrap();
    let catalog = column_catalog::catalog_snapshot(&snapshot, 0, schema.id.unwrap()).unwrap();
    let blocks = catalog.block_pages().next_page(2).unwrap();
    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0].rows, 1025);
    let view = View::Read(&snapshot, 0, None);
    let access = view.column_access();
    let cancel = AtomicBool::new(false);
    let projection = [false, false, true];
    let mut keyed = Vec::new();
    view.for_each_primary_prefix(
        "default.sample",
        &schema,
        &[Cell::Int(2)],
        &cancel,
        Some(&projection),
        &mut |(_, row)| {
            keyed.push(row);
            Ok(true)
        },
    )
    .unwrap();
    let mut values = Vec::new();
    view.for_each_primary_prefix_values(
        "default.sample",
        &schema,
        &[Cell::Int(2)],
        &cancel,
        Some(&projection),
        &mut |row| {
            values.push(row);
            Ok(true)
        },
    )
    .unwrap();
    assert_eq!(values, keyed);
    assert_eq!(values.len(), 2);
    assert!(values.iter().all(|row| row[2] == Cell::Text(wide.clone())));
    drop(access);
    drop(snapshot);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn readonly_values_and_prefix_match_keyed_scan_without_output_keys() {
    use crate::engine::Engine;
    use crate::kv::{Database, ReadableDatabase};
    use crate::storage::column_layout::{SealBudget, try_auto_seal_table};
    use crate::storage::{
        COLUMN_BATCH_TRACE, COLUMN_OUTPUT_KEY_TRACE, DATABASE_FILE, RowScan, View, column_catalog,
        column_mvcc,
    };
    use crate::types::Cell;
    use std::sync::atomic::AtomicBool;

    let path = std::env::temp_dir().join(format!(
        "mors-values-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = Engine::open_column_candidate(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    session
        .execute(
            "CREATE TABLE sample(a INT, b INT, payload VARCHAR(100), PRIMARY KEY(a,b))",
            &[],
            false,
        )
        .unwrap();
    session
        .execute(
            "CREATE TABLE no_pk(a INT, b INT, payload VARCHAR(100))",
            &[],
            false,
        )
        .unwrap();
    let values = (0..256)
        .map(|i| format!("({},{i},'payload-{i}')", if i < 128 { 1 } else { 3 }))
        .collect::<Vec<_>>()
        .join(",");
    session
        .execute(&format!("INSERT INTO sample VALUES {values}"), &[], false)
        .unwrap();
    session
        .execute(&format!("INSERT INTO no_pk VALUES {values}"), &[], false)
        .unwrap();
    drop(session);
    drop(engine);
    let db = Database::builder().open(path.join(DATABASE_FILE)).unwrap();
    db.enable_column_candidate();
    let snapshot = db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let access = view.column_access();
    let schema = view.schema("default.sample").unwrap();
    let no_pk_schema = view.schema("default.no_pk").unwrap();
    drop(access);
    drop(snapshot);
    assert!(matches!(
        try_auto_seal_table(
            &db,
            0,
            schema.id.unwrap(),
            &schema.primary,
            256,
            1,
            SealBudget {
                max_rows: 256,
                max_bytes: 1024 * 1024,
                max_blocks: 8
            }
        )
        .unwrap(),
        Some(column_mvcc::CommitOutcome::Committed(_))
    ));
    assert!(matches!(
        try_auto_seal_table(
            &db,
            0,
            no_pk_schema.id.unwrap(),
            &no_pk_schema.primary,
            256,
            1,
            SealBudget {
                max_rows: 256,
                max_bytes: 1024 * 1024,
                max_blocks: 8
            }
        )
        .unwrap(),
        Some(column_mvcc::CommitOutcome::Committed(_))
    ));
    let snapshot = db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let _access = view.column_access();
    let cancel = AtomicBool::new(false);
    let projection = [false, false, true];
    let mut no_pk_baseline = Vec::new();
    view.scan_rows(
        "default.no_pk",
        &cancel,
        RowScan {
            projection: Some(&projection),
            ..Default::default()
        },
        None,
        &mut |(_, row)| {
            no_pk_baseline.push(row);
            Ok(true)
        },
    )
    .unwrap();
    COLUMN_OUTPUT_KEY_TRACE.with(|c| c.set(0));
    let mut no_pk_values = Vec::new();
    view.scan_rows_values(
        "default.no_pk",
        &cancel,
        RowScan {
            projection: Some(&projection),
            ..Default::default()
        },
        None,
        &mut |row| {
            no_pk_values.push(row);
            Ok(true)
        },
    )
    .unwrap();
    assert_eq!(no_pk_values, no_pk_baseline);
    assert_eq!(no_pk_values.len(), 256);
    assert_eq!(COLUMN_OUTPUT_KEY_TRACE.with(|c| c.get()), 0);
    let mut baseline = Vec::new();
    view.scan_rows(
        "default.sample",
        &cancel,
        RowScan {
            projection: Some(&projection),
            ..Default::default()
        },
        None,
        &mut |(_, row)| {
            baseline.push(row);
            Ok(true)
        },
    )
    .unwrap();
    assert_eq!(baseline.len(), 256);
    COLUMN_OUTPUT_KEY_TRACE.with(|c| c.set(0));
    let mut actual = Vec::new();
    view.scan_rows_values(
        "default.sample",
        &cancel,
        RowScan {
            projection: Some(&projection),
            ..Default::default()
        },
        None,
        &mut |row| {
            actual.push(row);
            Ok(true)
        },
    )
    .unwrap();
    assert_eq!(actual, baseline);
    assert_eq!(COLUMN_OUTPUT_KEY_TRACE.with(|c| c.get()), 0);
    for key in [1, 2, 3] {
        let mut keyed = Vec::new();
        view.for_each_primary_prefix(
            "default.sample",
            &schema,
            &[Cell::Int(key)],
            &cancel,
            Some(&projection),
            &mut |(_, row)| {
                keyed.push(row);
                Ok(true)
            },
        )
        .unwrap();
        COLUMN_OUTPUT_KEY_TRACE.with(|c| c.set(0));
        let mut values = Vec::new();
        view.for_each_primary_prefix_values(
            "default.sample",
            &schema,
            &[Cell::Int(key)],
            &cancel,
            Some(&projection),
            &mut |row| {
                values.push(row);
                Ok(true)
            },
        )
        .unwrap();
        assert_eq!(values, keyed);
        assert_eq!(COLUMN_OUTPUT_KEY_TRACE.with(|c| c.get()), 0);
        if key == 2 {
            let catalog =
                column_catalog::catalog_snapshot(&snapshot, 0, schema.id.unwrap()).unwrap();
            let payload_id = catalog.schema.columns[2].id;
            COLUMN_BATCH_TRACE.with(|trace| {
                let trace = trace.borrow();
                let trace = trace.as_ref().unwrap();
                assert!(!trace.blocks.is_empty());
                assert!(trace.columns.iter().all(|(_, id)| *id != payload_id));
            });
        }
    }
    let mut point = Vec::new();
    view.for_each_primary_prefix_values(
        "default.sample",
        &schema,
        &[Cell::Int(1), Cell::Int(5)],
        &cancel,
        Some(&projection),
        &mut |row| {
            point.push(row);
            Ok(true)
        },
    )
    .unwrap();
    assert_eq!(
        point,
        vec![vec![Cell::Null, Cell::Null, Cell::Text("payload-5".into())]]
    );
    drop(_access);
    drop(snapshot);
    drop(db);

    let engine = Engine::open_column_candidate(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    // Exercise the SQL consumer, not just the values-only storage API.
    // Compare the read-only SELECT with the keyed scan over the same data.
    let snapshot = engine.test_db().begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let access = view.column_access();
    let mut baseline = Vec::new();
    view.scan_rows(
        "default.sample",
        &cancel,
        RowScan::default(),
        None,
        &mut |(_, row)| {
            baseline.push(vec![row[1].clone(), row[2].clone()]);
            Ok(true)
        },
    )
    .unwrap();
    drop(access);
    drop(snapshot);
    let mut session = engine.session();
    COLUMN_OUTPUT_KEY_TRACE.with(|c| c.set(0));
    let rows = session
        .execute("SELECT b, payload FROM sample", &[], false)
        .unwrap()
        .rows;
    assert_eq!(rows, baseline);
    assert_eq!(COLUMN_OUTPUT_KEY_TRACE.with(|c| c.get()), 0);
    let _guard = crate::exec_guard::with_knobs(crate::exec_guard::ExecutionKnobs {
        disable_batch_aggregate: true,
        ..Default::default()
    });
    COLUMN_OUTPUT_KEY_TRACE.with(|c| c.set(0));
    assert_eq!(
        session
            .execute("SELECT SUM(b) FROM sample", &[], false)
            .unwrap()
            .rows,
        vec![vec![Cell::Int((0..256).sum())]]
    );
    assert_eq!(COLUMN_OUTPUT_KEY_TRACE.with(|c| c.get()), 0);
    drop(_guard);
    let old = engine.test_db().begin_read().unwrap();
    for sql in [
        "UPDATE sample SET a=2, payload='updated' WHERE a=1 AND b=5",
        "DELETE FROM sample WHERE a=1 AND b=6",
        "INSERT INTO sample VALUES (2,1000,'inserted')",
    ] {
        session.execute(sql, &[], false).unwrap();
    }
    let new = engine.test_db().begin_read().unwrap();
    for (snapshot, expected) in [(&old, 0), (&new, 2)] {
        let view = View::Read(snapshot, 0, None);
        let _access = view.column_access();
        let mut keyed = Vec::new();
        view.for_each_primary_prefix(
            "default.sample",
            &schema,
            &[Cell::Int(2)],
            &cancel,
            Some(&projection),
            &mut |(_, row)| {
                keyed.push(row);
                Ok(true)
            },
        )
        .unwrap();
        COLUMN_OUTPUT_KEY_TRACE.with(|c| c.set(0));
        let mut values = Vec::new();
        view.for_each_primary_prefix_values(
            "default.sample",
            &schema,
            &[Cell::Int(2)],
            &cancel,
            Some(&projection),
            &mut |row| {
                values.push(row);
                Ok(true)
            },
        )
        .unwrap();
        assert_eq!(values, keyed);
        assert_eq!(values.len(), expected);
        assert_eq!(COLUMN_OUTPUT_KEY_TRACE.with(|c| c.get()), 0);
    }
    drop(new);
    drop(old);
    session.execute("BEGIN", &[], false).unwrap();
    session
        .execute("INSERT INTO sample VALUES (2,1001,'private')", &[], false)
        .unwrap();
    session.execute("SAVEPOINT s", &[], false).unwrap();
    session
        .execute(
            "UPDATE sample SET payload='private-update' WHERE a=1 AND b=7",
            &[],
            false,
        )
        .unwrap();
    session
        .execute("DELETE FROM sample WHERE a=1 AND b=8", &[], false)
        .unwrap();
    let check_write = |session: &crate::engine::Session| {
        let view = session.test_write_view().unwrap();
        let _access = view.column_access();
        let mut keyed = Vec::new();
        view.scan_rows(
            "default.sample",
            &cancel,
            RowScan::default(),
            None,
            &mut |(_, row)| {
                keyed.push(row);
                Ok(true)
            },
        )
        .unwrap();
        let mut values = Vec::new();
        view.scan_rows_values(
            "default.sample",
            &cancel,
            RowScan::default(),
            None,
            &mut |row| {
                values.push(row);
                Ok(true)
            },
        )
        .unwrap();
        assert_eq!(values, keyed);
        values
    };
    let rows = check_write(&session);
    assert!(rows.contains(&vec![
        Cell::Int(1),
        Cell::Int(7),
        Cell::Text("private-update".into())
    ]));
    assert!(!rows.contains(&vec![
        Cell::Int(1),
        Cell::Int(8),
        Cell::Text("payload-8".into())
    ]));
    assert!(rows.contains(&vec![
        Cell::Int(2),
        Cell::Int(1001),
        Cell::Text("private".into())
    ]));
    session
        .execute("ROLLBACK TO SAVEPOINT s", &[], false)
        .unwrap();
    let rows = check_write(&session);
    assert!(rows.contains(&vec![
        Cell::Int(1),
        Cell::Int(7),
        Cell::Text("payload-7".into())
    ]));
    assert!(rows.contains(&vec![
        Cell::Int(1),
        Cell::Int(8),
        Cell::Text("payload-8".into())
    ]));
    assert!(rows.contains(&vec![
        Cell::Int(2),
        Cell::Int(1001),
        Cell::Text("private".into())
    ]));
    session.execute("ROLLBACK", &[], false).unwrap();
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn retry_only_proven_budget_failures() {
    use super::*;
    let budget = || crate::types::Error::resource("column scan budget exceeded");
    let stopped = || crate::types::Error::resource("parallel scan stopped");
    let other = || crate::types::Error::new(1105, "HY000", "earlier storage error");
    assert!(retryable_parallel_errors::<()>(&[
        Some(Err(budget())),
        Some(Err(stopped())),
        None
    ]));
    assert!(!retryable_parallel_errors::<()>(&[
        Some(Err(budget())),
        Some(Err(other()))
    ]));
    assert!(!retryable_parallel_errors::<()>(&[Some(Err(stopped()))]));
    let mut attempts = Vec::new();
    let result = retry_with_fewer_workers(8, |workers, retry| {
        attempts.push(workers);
        *retry = workers > 2;
        Ok(if *retry { None } else { Some(7) })
    })
    .unwrap();
    assert_eq!(attempts, [8, 4, 2]);
    assert_eq!(result, Some(7));
}

#[test]
fn q15_parallel_attempt_and_fallback() {
    use crate::batch::TEST_CTE_TELEMETRY;
    use crate::cte_diagnostics::TEST_EVENTS;
    use crate::engine::Engine;
    use crate::storage::View;
    use crate::storage::column_layout::{SealBudget, try_auto_seal_table};
    use std::sync::atomic::Ordering;

    if std::thread::available_parallelism().unwrap().get() < 2 {
        eprintln!("Q15 parallel evidence unavailable: fewer than two CPUs");
        return;
    }
    if std::env::var_os("MORS_TEST_Q15_RETRY_CHILD").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "storage::column_engine_read::authoritative_tests::q15_parallel_attempt_and_fallback", "--nocapture"])
            .env("MORS_TEST_Q15_RETRY_CHILD", "1")
            .env("MORS_EXEC_ENGINE", "legacy")
            .env("MORS_SCAN_DIAGNOSTIC", "1")
            .env("MORS_PARALLEL_WORKERS", "2")
            .env_remove("MORS_BATCH_TELEMETRY")
            .env_remove("MORS_BATCH_OPERATOR_TRACE")
            .status().unwrap();
        assert!(status.success(), "Q15 evidence child failed: {status}");
        return;
    }
    let path = std::env::temp_dir().join(format!(
        "q15-parallel-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = Engine::open_column_candidate(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    for statement in [
        "CREATE TABLE source_rows (k INT, p DECIMAL(15,2), d DECIMAL(15,2), dt DATE)",
        "CREATE TABLE sellers (k INT, name VARCHAR(50), address VARCHAR(80), phone VARCHAR(25))",
        "INSERT INTO sellers VALUES (1,'one','address','1'),(2,'two','address','2')",
        "INSERT INTO source_rows VALUES (1,20.00,0.10,'1995-12-01'),(2,18.00,0.00,'1996-02-29'),(1,20.00,0.10,'1995-12-01'),(2,18.00,0.00,'1996-02-29'),(1,20.00,0.10,'1995-12-01'),(2,18.00,0.00,'1996-02-29'),(1,20.00,0.10,'1995-12-01'),(2,18.00,0.00,'1996-02-29')",
    ] {
        session.execute(statement, &[], false).unwrap();
    }
    let db = engine.test_db();
    let schema = {
        let tx = db.begin_read().unwrap();
        let view = View::Read(&tx, 0, None);
        let _access = view.column_access();
        view.schema("default.source_rows").unwrap()
    };
    for _ in 0..8 {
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
                    max_blocks: 1024
                }
            )
            .unwrap()
            .is_some()
        );
    }
    let tx = db.begin_read().unwrap();
    let catalog = catalog::catalog_snapshot(&tx, 0, schema.id.unwrap()).unwrap();
    assert!(catalog.block_count >= 8);
    println!("q15 fixture cold_blocks={}", catalog.block_count);
    drop(catalog);
    drop(tx);
    let statement = "WITH revenue AS (SELECT k AS supplier_no, SUM(p * (1 - d)) AS total_revenue FROM source_rows WHERE dt >= DATE '1995-12-01' AND dt < DATE '1995-12-01' + INTERVAL '3' MONTH GROUP BY k) SELECT s.k, s.name, s.address, s.phone, r.total_revenue FROM sellers s, revenue r WHERE s.k = r.supplier_no AND r.total_revenue = (SELECT MAX(total_revenue) FROM revenue) ORDER BY s.k";
    TEST_CTE_TELEMETRY.set(Some(true));
    PARALLEL_COUNT_TEST_ENABLED.with(|v| v.set(false));
    let expected = session.execute(statement, &[], false).unwrap();
    println!(
        "q15 serial result {}",
        serde_json::to_string(&expected).unwrap()
    );
    PARALLEL_COUNT_TEST_ENABLED.with(|v| v.set(true));
    PARALLEL_COUNT_TEST_LIMIT.with(|v| v.set(Some(2)));
    for budget in [None, Some(1)] {
        TEST_EVENTS.with(|events| events.borrow_mut().clear());
        PARALLEL_OUTCOME.with(|v| v.set(0));
        PARALLEL_GROUP_BUDGET.with(|v| v.set(budget));
        let actual = session.execute(statement, &[], false).unwrap();
        assert_eq!(
            serde_json::to_vec(&actual).unwrap(),
            serde_json::to_vec(&expected).unwrap()
        );
        println!(
            "q15 result budget={budget:?} {}",
            serde_json::to_string(&actual).unwrap()
        );
        let outcome = PARALLEL_OUTCOME.with(|v| v.get());
        TEST_EVENTS.with(|events| {
            let events = events.borrow();
            for e in events.iter() {
                println!("q15 budget={budget:?} {e}");
            }
            assert!(
                events
                    .iter()
                    .any(|e| e.contains("event=parallel_attempt_start ")
                        && e.contains("workers=2")),
                "{events:#?}"
            );
            if budget.is_some() {
                assert_eq!(outcome & 19, 19);
                assert!(
                    events
                        .iter()
                        .any(|e| e.contains("event=parallel_attempt_terminal ")
                            && e.contains("status=fallback")
                            && e.contains("published_rows=0")),
                    "{events:#?}"
                );
                assert!(
                    events
                        .iter()
                        .any(|e| e.contains("event=parallel_sequential_takeover ")),
                    "{events:#?}"
                );
            } else {
                assert_eq!(outcome & 7, 5);
                assert!(
                    events
                        .iter()
                        .any(|e| e.contains("event=parallel_attempt_terminal ")
                            && e.contains("status=ok")),
                    "{events:#?}"
                );
            }
        });
    }
    PARALLEL_GROUP_BUDGET.with(|v| v.set(None));
    TEST_EVENTS.with(|events| events.borrow_mut().clear());
    PARALLEL_AGGREGATE_ATTEMPTS.with(|v| v.borrow_mut().clear());
    PARALLEL_COUNT_CANCEL.with(|v| v.set(true));
    let error = session.execute(statement, &[], false).unwrap_err();
    PARALLEL_COUNT_CANCEL.with(|v| v.set(false));
    assert_eq!(error.code, 1317);
    PARALLEL_AGGREGATE_ATTEMPTS.with(|v| {
        let attempts = v.borrow();
        assert_eq!((attempts[0].0, attempts[0].1), (2, 2));
    });
    TEST_EVENTS.with(|events| {
        let events = events.borrow();
        assert!(
            events
                .iter()
                .any(|e| e.contains("event=parallel_attempt_terminal ")
                    && e.contains("status=cancelled")
                    && e.contains("published_rows=0"))
        );
        assert!(
            !events
                .iter()
                .any(|e| e.contains("event=parallel_sequential_takeover "))
        );
    });
    session.cancel.store(false, Ordering::Release);
    // Exercise failures after scan completion with a real cold view and workers.
    // This is a controlled reducer test, separate from the SQL budget injection.
    struct FailAt(&'static str);
    impl crate::storage::ParallelBlockReducer for FailAt {
        type State = ();
        fn new_state(&self, _: usize) -> Self::State {}
        fn add_row(
            &self,
            _: &mut Self::State,
            row: crate::batch::RowRef<'_>,
        ) -> crate::types::Result<()> {
            if self.0 == "hot" && matches!(row, crate::batch::RowRef::Cells(_)) {
                Err(crate::types::Error::resource("test hot failure"))
            } else {
                Ok(())
            }
        }
        fn validate(
            &self,
            _: &Self::State,
            _: &mut dyn FnMut() -> crate::types::Result<()>,
        ) -> crate::types::Result<()> {
            if self.0 == "validate" {
                Err(crate::types::Error::resource("test validation failure"))
            } else {
                Ok(())
            }
        }
        fn merge(&self, _: &mut Self::State, _: Self::State) -> crate::types::Result<()> {
            if self.0 == "merge" {
                Err(crate::types::Error::resource("test merge failure"))
            } else {
                Ok(())
            }
        }
    }
    session
        .execute(
            "INSERT INTO source_rows VALUES (1,1.00,0.00,'1995-12-01')",
            &[],
            false,
        )
        .unwrap();
    let tx = db.begin_read().unwrap();
    let read = mvcc::ReadView::borrow_snapshot(&tx).unwrap();
    let inputs = crate::storage::column_layout::scan_coverage(
        &read,
        0,
        schema.id.unwrap(),
        8192,
        crate::types::MAX_SCAN / 16,
    )
    .unwrap();
    for stage in ["validate", "merge", "hot"] {
        TEST_EVENTS.with(|events| events.borrow_mut().clear());
        PARALLEL_AGGREGATE_ATTEMPTS.with(|v| v.borrow_mut().clear());
        let query_id = if stage == "hot" {
            "00000000-0000-4000-8000-000000000001"
        } else {
            stage
        };
        let scan_guard = crate::scan_diagnostic::StatementGuard::start(query_id);
        let cte_guard = crate::cte_diagnostics::Statement::start(query_id, true);
        let binding = crate::cte_diagnostics::CteReference {
            factor: 1,
            id: crate::cte_diagnostics::CteId {
                scope: 0,
                ordinal: 0,
            },
            select_position: None,
            source_index: 0,
        };
        crate::cte_diagnostics::install(vec![binding]);
        let producer =
            crate::cte_diagnostics::start_producer(Some(crate::cte_diagnostics::Reference {
                binding,
                consumer: "direct",
            }));
        let _producer_guard = crate::cte_diagnostics::enter_producer(producer);
        if stage == "hot" {
            crate::cte_diagnostics::record("producer_start", || {
                "producer_run=1 producer_cte=0:0 ordered=true scan_id=unverified".to_owned()
            });
        }
        if stage == "hot" {
            let view = View::Read(&tx, 0, None);
            let _access = view.column_access();
            assert!(
                view.parallel_aggregate::<crate::query::ParallelPredicate, _>(
                    "default.source_rows",
                    &schema,
                    &session.cancel,
                    &[],
                    &FailAt(stage),
                    None,
                )
                .unwrap()
                .is_none()
            );
            TEST_EVENTS.with(|events| {
                let events = events.borrow();
                assert!(
                    events
                        .iter()
                        .any(|e| e.contains("event=parallel_hot_fallback "))
                );
                assert!(
                    !events
                        .iter()
                        .any(|e| e.contains("event=parallel_sequential_takeover "))
                );
            });
            view.for_each_batch_filtered(
                "default.source_rows",
                &schema,
                &session.cancel,
                None,
                &|_, _| true,
                &[],
                None,
                &mut |_| Ok(true),
            )
            .unwrap();
        } else {
            assert!(
                parallel_aggregate_cold::<crate::query::ParallelPredicate, _>(
                    &read,
                    0,
                    schema.id.unwrap(),
                    &schema,
                    &inputs,
                    &session.cancel,
                    2,
                    &[],
                    &FailAt(stage),
                    None,
                )
                .unwrap()
                .is_none()
            );
        }
        PARALLEL_AGGREGATE_ATTEMPTS.with(|v| {
            let attempts = v.borrow();
            assert_eq!((attempts[0].0, attempts[0].1), (2, 2));
        });
        TEST_EVENTS.with(|events| {
            let events = events.borrow();
            for event in events.iter() {
                println!("controlled-{stage} {event}");
            }
            if stage == "hot" {
                assert!(
                    events
                        .iter()
                        .any(|event| event.contains("event=parallel_attempt_terminal ")
                            && event.contains("status=ok"))
                );
                assert!(
                    events
                        .iter()
                        .any(|event| event.contains("event=parallel_sequential_takeover "))
                );
            } else {
                let phase = if stage == "validate" {
                    "worker_or_validate"
                } else {
                    "merge"
                };
                assert!(events.iter().any(|event| {
                    event.contains("event=parallel_attempt_terminal ")
                        && event.contains("status=fallback")
                        && event.contains(&format!("phase={phase}"))
                }));
                assert!(
                    !events
                        .iter()
                        .any(|event| event.contains("event=parallel_sequential_takeover "))
                );
            }
        });
        if stage == "hot" {
            crate::cte_diagnostics::record("producer_terminal", || {
                "producer_run=1 producer_cte=0:0 status=ok wall_ns=0 cpu_ns=unavailable scan_id=unverified".to_owned()
            });
        }
        cte_guard.finish(true);
        scan_guard.finish(true);
    }
    drop(read);
    drop(tx);
    PARALLEL_COUNT_TEST_ENABLED.with(|v| v.set(false));
    PARALLEL_COUNT_TEST_LIMIT.with(|v| v.set(None));
    TEST_CTE_TELEMETRY.set(None);
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn sql_large_cold_aggregate_matches_scalar_with_overlays() {
    let _legacy = crate::execute::route::with_legacy_mode();
    use crate::engine::Engine;
    use crate::exec_guard::{ExecutionKnobs, reset_stats, snapshot_stats, with_knobs};
    use crate::storage::column_layout::{SealBudget, try_auto_seal_table};
    use crate::storage::{DATABASE_FILE, View};
    use std::sync::atomic::Ordering;

    fn shared<T: Send + Sync>() {}
    shared::<mvcc::ReadView<'static>>();
    shared::<ScanInputs>();

    let path = std::env::temp_dir().join(format!(
        "mors-cold-aggregate-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = Engine::open_column_candidate(&path).unwrap();
    // This fixture sizes the cold blocks explicitly after loading the rows.
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    let sql = |session: &mut crate::engine::Session, statement: &str| {
        PARALLEL_OUTCOME.with(|slot| slot.set(0));
        session
            .execute(statement, &[], false)
            .unwrap_or_else(|error| panic!("{statement}: {error:?}"))
    };
    sql(
        &mut session,
        "CREATE TABLE sample(id INT PRIMARY KEY, a BIGINT, b INT, price DECIMAL(12,2), factor DECIMAL(6,2), day_col DATE, u BIGINT UNSIGNED, quantity DECIMAL(15,2), label VARCHAR(20), category CHAR(4), prefix_probe DECIMAL(38,0), `@@auto_increment_offset` INT)",
    );
    for start in (0..60_000).step_by(250) {
        let values = (start..start + 250)
            .map(|i| {
                let a = if i % 11 == 0 {
                    "NULL".to_string()
                } else if i == 1 {
                    "-1".to_string()
                } else {
                    (i % 7).to_string()
                };
                let price = if i % 13 == 0 {
                    "NULL".to_string()
                } else {
                    format!("{}.25", i % 100)
                };
                let u = if i % 13 == 0 {
                    "NULL"
                } else if i % 2 == 0 {
                    "18446744073709551615"
                } else {
                    "0"
                };
                let quantity = if i % 17 == 0 {
                    "NULL".to_owned()
                } else {
                    format!("{}.00", i % 30)
                };
                let day = match i % 7 {
                    0 => "NULL",
                    1 => "'1993-12-31'",
                    2 | 3 => "'1994-01-01'",
                    4 | 5 => "'1994-12-31'",
                    _ => "'1995-01-01'",
                };
                let factor = match i % 11 {
                    0 => "NULL",
                    1 => "0.01",
                    2 => "0.02",
                    3 => "0.05",
                    _ => "0.04",
                };
                let label = if i % 11 == 0 {
                    "NULL"
                } else if i % 2 == 0 {
                    "'alpha'"
                } else {
                    "'beta'"
                };
                let category = if i % 13 == 0 {
                    "NULL"
                } else if i % 3 == 0 {
                    "'x'"
                } else {
                    "'y'"
                };
                let prefix_probe = match i {
                    0 => "-1",
                    4096 => "99999999999999999999999999999999999999",
                    4097 => "1",
                    _ => "NULL",
                };
                format!(
                    "({i},{a},{},{price},{factor},{day},{u},{quantity},{label},{category},{prefix_probe},NULL)",
                    i % 5
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        sql(&mut session, &format!("INSERT INTO sample VALUES {values}"));
    }
    sql(
        &mut session,
        "CREATE TABLE wide_keys(id INT PRIMARY KEY, k0 VARCHAR(4000), k1 VARCHAR(4000), k2 VARCHAR(4000), k3 VARCHAR(4000), k4 VARCHAR(4000), k5 VARCHAR(4000), k6 VARCHAR(4000), k7 VARCHAR(4000))",
    );
    let wide = format!("'{}'", "x".repeat(4_000));
    for id in 0..8 {
        sql(
            &mut session,
            &format!(
                "INSERT INTO wide_keys VALUES ({id},{})",
                [wide.as_str(); 8].join(",")
            ),
        );
    }
    drop(session);
    drop(engine);
    let db = Database::builder().open(path.join(DATABASE_FILE)).unwrap();
    db.enable_column_candidate();
    let snapshot = db.begin_read().unwrap();
    let schema = {
        let view = View::Read(&snapshot, 0, None);
        let _access = view.column_access();
        view.schema("default.sample").unwrap()
    };
    let wide_schema = {
        let view = View::Read(&snapshot, 0, None);
        let _access = view.column_access();
        view.schema("default.wide_keys").unwrap()
    };
    drop(snapshot);
    for _ in 0..8 {
        assert!(matches!(
            try_auto_seal_table(
                &db,
                0,
                wide_schema.id.unwrap(),
                &wide_schema.primary,
                1,
                4 * 1024 * 1024,
                SealBudget {
                    max_rows: 1,
                    max_bytes: 4 * 1024 * 1024,
                    max_blocks: 1024
                }
            )
            .unwrap(),
            Some(mvcc::CommitOutcome::Committed(_))
        ));
    }
    let mut blocks = 0;
    let forced_large = try_auto_seal_table(
        &db,
        0,
        schema.id.unwrap(),
        &schema.primary,
        4096,
        4 * 1024 * 1024,
        SealBudget {
            max_rows: 4096,
            max_bytes: 4 * 1024 * 1024,
            max_blocks: 1024,
        },
    )
    .unwrap();
    match forced_large {
        None | Some(mvcc::CommitOutcome::Committed(_)) => {}
        Some(mvcc::CommitOutcome::Rejected(error) | mvcc::CommitOutcome::Unknown(error)) => {
            panic!("large block seal failed: {error}")
        }
    }
    loop {
        match try_auto_seal_table(
            &db,
            0,
            schema.id.unwrap(),
            &schema.primary,
            1024,
            1024 * 1024,
            SealBudget {
                max_rows: 1024,
                max_bytes: 1024 * 1024,
                max_blocks: 1024,
            },
        )
        .unwrap()
        {
            Some(mvcc::CommitOutcome::Committed(_)) => blocks += 1,
            None => break,
            Some(mvcc::CommitOutcome::Rejected(error) | mvcc::CommitOutcome::Unknown(error)) => {
                panic!("seal failed: {error}")
            }
        }
    }
    let snapshot = db.begin_read().unwrap();
    let catalog = catalog::catalog_snapshot(&snapshot, 0, schema.id.unwrap()).unwrap();
    let cold_blocks = catalog.block_count;
    let mut pages = catalog.block_pages();
    let mut large_blocks = 0usize;
    let mut cold_rows = 0usize;
    loop {
        let page = pages.next_page(1).unwrap();
        let Some(block) = page.into_iter().next() else {
            break;
        };
        cold_rows += block.rows as usize;
        if block.rows == 4096 {
            large_blocks += 1;
            eprintln!(
                "large block rows={} encoded={} metadata={}",
                block.rows,
                block.encoded_bytes,
                catalog::encoded_block_bytes(&block).unwrap()
            );
        }
    }
    assert!(large_blocks > 0);
    let read = mvcc::ReadView::borrow_snapshot(&snapshot).unwrap();
    let inputs = crate::storage::column_layout::scan_coverage(
        &read,
        0,
        schema.id.unwrap(),
        8192,
        crate::types::MAX_SCAN / 16,
    )
    .unwrap();
    let cancel = std::sync::atomic::AtomicBool::new(false);
    // Exercise a partial final wave and verify the actual lifetime of this
    // attempt's workers, independently of scheduler stack samples.
    let worker_count = (2..=16)
        .find(|n| !(cold_blocks as usize).is_multiple_of(*n))
        .unwrap();
    PARALLEL_AGGREGATE_ATTEMPTS.with(|slot| slot.borrow_mut().clear());
    let state = parallel_aggregate_cold::<crate::query::ParallelPredicate, _>(
        &read,
        0,
        schema.id.unwrap(),
        &schema,
        &inputs,
        &cancel,
        worker_count,
        &[],
        &super::rocks_scan_tests::TestReducer,
        None,
    )
    .unwrap()
    .unwrap();
    assert_eq!(state.0, cold_rows);
    PARALLEL_AGGREGATE_ATTEMPTS.with(|slot| {
        let attempts = slot.borrow();
        assert_eq!(attempts.len(), 1);
        let (spawned, exited, blocks) = &attempts[0];
        assert_eq!((*spawned, *exited), (worker_count, worker_count));
        assert_eq!(blocks.iter().sum::<usize>(), cold_blocks as usize);
        assert!(blocks.iter().any(|count| *count > 1));
        assert_ne!(blocks.iter().min(), blocks.iter().max());
        eprintln!("cold worker lifecycle: spawned={spawned} exited={exited} blocks={blocks:?}");
    });
    PARALLEL_AGGREGATE_ATTEMPTS.with(|slot| slot.borrow_mut().clear());
    PARALLEL_COUNT_CANCEL.with(|slot| slot.set(true));
    let cancelled = parallel_aggregate_cold::<crate::query::ParallelPredicate, _>(
        &read,
        0,
        schema.id.unwrap(),
        &schema,
        &inputs,
        &cancel,
        2,
        &[],
        &super::rocks_scan_tests::TestReducer,
        None,
    )
    .unwrap_err();
    PARALLEL_COUNT_CANCEL.with(|slot| slot.set(false));
    assert_eq!(cancelled.code, 1317);
    PARALLEL_AGGREGATE_ATTEMPTS.with(|slot| {
        let attempts = slot.borrow();
        assert_eq!(attempts.len(), 1);
        assert_eq!((attempts[0].0, attempts[0].1), (2, 2));
    });
    cancel.store(false, Ordering::Release);
    PARALLEL_COUNT_CANCEL.with(|slot| slot.set(true));
    let cancelled = parallel_count_cold(
        &read,
        0,
        schema.id.unwrap(),
        &schema,
        &inputs,
        &cancel,
        4,
        &[None],
    )
    .unwrap_err();
    PARALLEL_COUNT_CANCEL.with(|slot| slot.set(false));
    assert_eq!(cancelled.code, 1317);
    assert!(PARALLEL_COUNT_STARTED.with(|slot| slot.get()) > 0);
    cancel.store(false, Ordering::Release);
    let first_blocks = catalog.block_pages().next_page(2).unwrap();
    assert_eq!(first_blocks.len(), 2);
    let mut damaged = ScanInputs::default();
    damaged.coverage.insert(
        first_blocks[0].block_id,
        vec![Coverage {
            offset: first_blocks[0].rows,
            row_id: u64::MAX,
            begin_seq: 1,
        }],
    );
    damaged.coverage.insert(
        first_blocks[1].block_id,
        vec![Coverage {
            offset: 0,
            row_id: u64::MAX,
            begin_seq: 1,
        }],
    );
    PARALLEL_AGGREGATE_ATTEMPTS.with(|slot| slot.borrow_mut().clear());
    assert!(
        parallel_aggregate_cold::<crate::query::ParallelPredicate, _>(
            &read,
            0,
            schema.id.unwrap(),
            &schema,
            &damaged,
            &cancel,
            2,
            &[],
            &super::rocks_scan_tests::TestReducer,
            None,
        )
        .unwrap()
        .is_none()
    );
    PARALLEL_AGGREGATE_ATTEMPTS.with(|slot| {
        let attempts = slot.borrow();
        assert_eq!(attempts.len(), 1);
        assert_eq!((attempts[0].0, attempts[0].1), (2, 2));
    });
    assert!(!cancel.load(Ordering::Acquire));
    // The later block fails first while the first worker is in the scan.
    // The serial scan must still expose the earlier block's different error.
    PARALLEL_COUNT_HOLD_FIRST.with(|slot| slot.set(true));
    let fallback = parallel_count_cold(
        &read,
        0,
        schema.id.unwrap(),
        &schema,
        &damaged,
        &cancel,
        2,
        &[None],
    )
    .unwrap();
    PARALLEL_COUNT_HOLD_FIRST.with(|slot| slot.set(false));
    assert!(fallback.is_none());
    assert!(PARALLEL_COUNT_PEER_STOPPED.with(|slot| slot.get()));
    assert!(PARALLEL_COUNT_STARTED.with(|slot| slot.get()) >= 2);
    assert!(!cancel.load(Ordering::Acquire));
    let projection = vec![false; schema.fields.len()];
    let serial_error = scan_rows(
        &read,
        0,
        schema.id.unwrap(),
        ScanRowsRequest {
            scan: ScanRequest {
                schema: &schema,
                projection: &projection,
                predicate_columns: &projection,
                inputs: &damaged,
                budget: crate::types::MAX_SCAN,
                cancel: &cancel,
            },
            private: &[],
            target: None,
        },
        |_| Ok(true),
        |_| Ok(true),
        |_, _| Ok(true),
    )
    .unwrap_err();
    assert!(
        serial_error
            .message
            .contains("coverage offset outside block"),
        "{serial_error:?}"
    );
    assert!(
        parallel_group_count_cold(
            &read,
            0,
            schema.id.unwrap(),
            &schema,
            &damaged,
            &cancel,
            2,
            &[1, 2],
            &[None],
            &super::rocks_scan_tests::TestReducer,
        )
        .unwrap()
        .is_none()
    );
    assert!(!cancel.load(Ordering::Acquire));
    damaged.coverage.remove(&first_blocks[0].block_id);
    assert!(
        parallel_count_cold(
            &read,
            0,
            schema.id.unwrap(),
            &schema,
            &damaged,
            &cancel,
            2,
            &[None],
        )
        .unwrap()
        .is_none()
    );
    assert!(!cancel.load(Ordering::Acquire));
    let mut wrong_schema = schema.clone();
    wrong_schema.fields[0].name.push_str("_wrong");
    let fallback = parallel_count_cold(
        &read,
        0,
        schema.id.unwrap(),
        &wrong_schema,
        &inputs,
        &cancel,
        4,
        &[None],
    )
    .unwrap();
    assert!(fallback.is_none());
    assert!(!cancel.load(Ordering::Acquire));
    let projection = vec![false; schema.fields.len()];
    let error = scan_rows(
        &read,
        0,
        schema.id.unwrap(),
        ScanRowsRequest {
            scan: ScanRequest {
                schema: &wrong_schema,
                projection: &projection,
                predicate_columns: &projection,
                inputs: &inputs,
                budget: crate::types::MAX_SCAN,
                cancel: &cancel,
            },
            private: &[],
            target: None,
        },
        |_| Ok(true),
        |_| Ok(true),
        |_, _| Ok(true),
    )
    .unwrap_err();
    assert!(error.message.contains("schema mismatch"), "{error:?}");
    assert!(PARALLEL_COUNT_STARTED.with(|slot| slot.get()) > 0);
    PARALLEL_COUNT_BUDGET.with(|slot| slot.set(Some(512)));
    let exhausted = parallel_count_cold(
        &read,
        0,
        schema.id.unwrap(),
        &schema,
        &inputs,
        &cancel,
        4,
        &[None],
    )
    .unwrap();
    PARALLEL_COUNT_BUDGET.with(|slot| slot.set(None));
    assert!(exhausted.is_none());
    assert!(PARALLEL_COUNT_STARTED.with(|slot| slot.get()) > 0);
    PARALLEL_GROUP_BUDGET.with(|slot| slot.set(Some(1)));
    assert!(
        parallel_group_count_cold(
            &read,
            0,
            schema.id.unwrap(),
            &schema,
            &inputs,
            &cancel,
            4,
            &[1, 2],
            &[None, Some(3)],
            &super::rocks_scan_tests::TestReducer,
        )
        .unwrap()
        .is_none()
    );
    PARALLEL_GROUP_BUDGET.with(|slot| slot.set(None));
    assert!(
        parallel_group_count_cold(
            &read,
            0,
            schema.id.unwrap(),
            &wrong_schema,
            &inputs,
            &cancel,
            4,
            &[1, 2],
            &[None],
            &super::rocks_scan_tests::TestReducer,
        )
        .unwrap()
        .is_none()
    );
    assert!(!cancel.load(Ordering::Acquire));
    PARALLEL_COUNT_CANCEL.with(|slot| slot.set(true));
    let error = match parallel_group_count_cold(
        &read,
        0,
        schema.id.unwrap(),
        &schema,
        &inputs,
        &cancel,
        4,
        &[1, 2],
        &[None],
        &super::rocks_scan_tests::TestReducer,
    ) {
        Err(error) => error,
        Ok(_) => panic!("group worker cancellation was ignored"),
    };
    PARALLEL_COUNT_CANCEL.with(|slot| slot.set(false));
    assert_eq!(error.code, 1317);
    cancel.store(false, Ordering::Release);
    assert!(
        cold_blocks >= 32,
        "only {cold_blocks} blocks after {blocks} seals"
    );
    drop(snapshot);
    drop(db);

    let engine = Engine::open_column_candidate(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    crate::storage::COLUMN_BATCH_TRACE.with(|slot| *slot.borrow_mut() = None);
    PARALLEL_COUNT_THREADS.with(|slot| slot.set(0));
    PARALLEL_COUNT_COMPLETED_THREADS.with(|slot| slot.set(0));
    PARALLEL_COUNT_COMPLETE.with(|slot| slot.set(false));
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM sample").rows,
        vec![vec![Cell::Int(60_000)]]
    );
    assert_eq!(PARALLEL_COUNT_THREADS.with(|slot| slot.get()), 0);
    assert!(crate::storage::COLUMN_BATCH_TRACE.with(|slot| slot.borrow().is_some()));
    PARALLEL_COUNT_TEST_ENABLED.with(|slot| slot.set(true));
    let old_snapshot = engine.test_db().begin_read().unwrap();
    sql(
        &mut session,
        "UPDATE sample SET a=3, price=100.00 WHERE id=10",
    );
    sql(&mut session, "DELETE FROM sample WHERE id=11");
    let old_view = View::Read(&old_snapshot, 0, None);
    let old_counts = {
        let _access = old_view.column_access();
        old_view
            .parallel_count(
                "default.sample",
                &schema,
                &session.cancel,
                &[None, Some(1), Some(3)],
            )
            .unwrap()
    };
    assert_eq!(old_counts.unwrap(), vec![60_000, 54_545, 55_384]);
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM sample").rows,
        vec![vec![Cell::Int(59_999)]]
    );
    drop(old_snapshot);
    sql(
        &mut session,
        "INSERT INTO sample VALUES (60000,NULL,3,12.50,0.04,'1994-01-01',NULL,23.00,'hot','x',NULL,NULL)",
    );
    assert_eq!(
        sql(&mut session, "SELECT a, price FROM sample WHERE id=10").rows,
        vec![vec![Cell::Int(3), Cell::Decimal("100.00".into())]]
    );
    assert!(
        sql(&mut session, "SELECT id FROM sample WHERE id=11")
            .rows
            .is_empty()
    );
    assert_eq!(
        sql(&mut session, "SELECT a FROM sample WHERE id=60000").rows,
        vec![vec![Cell::Null]]
    );
    PARALLEL_COUNT_THREADS.with(|slot| slot.set(0));
    PARALLEL_COUNT_COMPLETED_THREADS.with(|slot| slot.set(0));
    PARALLEL_COUNT_COMPLETE.with(|slot| slot.set(false));
    reset_stats();
    let started = std::time::Instant::now();
    let count = sql(
        &mut session,
        "SELECT COUNT(*), COUNT(a), COUNT(price) FROM sample",
    )
    .rows;
    let count_elapsed = started.elapsed();
    let count_threads = PARALLEL_COUNT_COMPLETED_THREADS.with(|slot| slot.get());
    let attempted_threads = PARALLEL_COUNT_THREADS.with(|slot| slot.get());
    let count_complete = PARALLEL_COUNT_COMPLETE.with(|slot| slot.get());
    let count_stats = snapshot_stats();
    PARALLEL_COUNT_TEST_LIMIT.with(|slot| slot.set(Some(1)));
    let started = std::time::Instant::now();
    let one_worker = sql(
        &mut session,
        "SELECT COUNT(*), COUNT(a), COUNT(price) FROM sample",
    )
    .rows;
    let one_worker_elapsed = started.elapsed();
    PARALLEL_COUNT_TEST_LIMIT.with(|slot| slot.set(None));
    assert_eq!(
        serde_json::to_vec(&count).unwrap(),
        serde_json::to_vec(&one_worker).unwrap()
    );
    let guard = with_knobs(ExecutionKnobs {
        disable_batch_aggregate: true,
        ..Default::default()
    });
    let started = std::time::Instant::now();
    let scalar_count = sql(
        &mut session,
        "SELECT COUNT(*), COUNT(a), COUNT(price) FROM sample",
    )
    .rows;
    let scalar_count_elapsed = started.elapsed();
    drop(guard);
    assert_eq!(
        serde_json::to_vec(&count).unwrap(),
        serde_json::to_vec(&scalar_count).unwrap()
    );
    assert_eq!(count[0][0], Cell::Int(60_000));
    let requested = std::env::var("MORS_PARALLEL_WORKERS")
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(8);
    for statement in [
        "SELECT SUM(b + @@auto_increment_offset) FROM sample",
        "SELECT SUM(b + `@@auto_increment_offset`) FROM sample",
        "SELECT SUM(price + b + @@auto_increment_offset) FROM sample",
        "SELECT SUM(price + b + `@@auto_increment_offset`) FROM sample",
        "SELECT COUNT(@@auto_increment_offset) FROM sample",
        "SELECT COUNT(`@@auto_increment_offset`) FROM sample",
    ] {
        let actual = sql(&mut session, statement);
        let outcome = PARALLEL_OUTCOME.with(|slot| slot.get());
        let guard = with_knobs(ExecutionKnobs {
            disable_batch_aggregate: true,
            ..Default::default()
        });
        let expected = sql(&mut session, statement);
        drop(guard);
        assert_eq!(actual.rows, expected.rows, "{statement}");
        if !statement.contains('`') {
            assert_eq!(outcome, 0, "{statement}");
        }
    }
    for (statement, empty) in [
        (
            "SELECT label,SUM(id + 1) FROM sample WHERE @@auto_increment_offset IS NULL GROUP BY label",
            true,
        ),
        (
            "SELECT label,SUM(id + 1) FROM sample WHERE `@@auto_increment_offset` IS NULL GROUP BY label",
            false,
        ),
        (
            "SELECT label,SUM(id + 1) FROM sample WHERE @@auto_increment_offset IS NOT NULL GROUP BY label",
            false,
        ),
        (
            "SELECT label,SUM(id + 1) FROM sample WHERE `@@auto_increment_offset` IS NOT NULL GROUP BY label",
            true,
        ),
        (
            "SELECT label,COUNT(*) FROM sample WHERE @@auto_increment_offset IS NOT NULL GROUP BY label",
            false,
        ),
        (
            "SELECT label,COUNT(*) FROM sample WHERE `@@auto_increment_offset` IS NOT NULL GROUP BY label",
            true,
        ),
    ] {
        let actual = sql(&mut session, statement);
        let outcome = PARALLEL_OUTCOME.with(|slot| slot.get());
        let guard = with_knobs(ExecutionKnobs {
            disable_batch_aggregate: true,
            ..Default::default()
        });
        let expected = sql(&mut session, statement);
        drop(guard);
        assert_eq!(actual.rows, expected.rows, "{statement}");
        assert_eq!(actual.rows.is_empty(), empty, "{statement}");
        if statement.contains("WHERE @@auto_increment_offset IS NOT NULL") {
            let baseline_sql = if statement.contains("COUNT(*)") {
                "SELECT label,COUNT(*) FROM sample GROUP BY label"
            } else {
                "SELECT label,SUM(id + 1) FROM sample GROUP BY label"
            };
            assert_eq!(actual.rows, sql(&mut session, baseline_sql).rows);
        }
        if statement.contains('`')
            && !empty
            && requested >= 2
            && std::thread::available_parallelism().unwrap().get() >= 2
        {
            assert_eq!(outcome & 7, 5, "{statement}: {outcome}");
        }
    }
    let wide_statement =
        "SELECT k0,k1,k2,k3,k4,k5,k6,k7,SUM(id) FROM wide_keys GROUP BY k0,k1,k2,k3,k4,k5,k6,k7";
    PARALLEL_GROUP_BUDGET.with(|slot| slot.set(Some(48 * 1024)));
    let wide_actual = sql(&mut session, wide_statement);
    let wide_outcome = PARALLEL_OUTCOME.with(|slot| slot.get());
    PARALLEL_GROUP_BUDGET.with(|slot| slot.set(None));
    let guard = with_knobs(ExecutionKnobs {
        disable_batch_aggregate: true,
        ..Default::default()
    });
    let wide_expected = sql(&mut session, wide_statement);
    drop(guard);
    assert_eq!(wide_actual.rows, wide_expected.rows);
    if requested >= 2 && std::thread::available_parallelism().unwrap().get() >= 2 {
        assert_eq!(
            wide_outcome & 19,
            19,
            "wide group budget did not trigger fallback: {wide_outcome}"
        );
    }
    for id in 8..10 {
        sql(
            &mut session,
            &format!(
                "INSERT INTO wide_keys VALUES ({id},{})",
                [wide.as_str(); 8].join(",")
            ),
        );
    }
    let actual = sql(&mut session, wide_statement);
    let outcome = PARALLEL_OUTCOME.with(|slot| slot.get());
    let guard = with_knobs(ExecutionKnobs {
        disable_batch_aggregate: true,
        ..Default::default()
    });
    let expected = sql(&mut session, wide_statement);
    drop(guard);
    assert_eq!(actual.rows, expected.rows);
    assert_eq!(actual.rows[0][8], Cell::Int(45));
    if requested >= 2 && std::thread::available_parallelism().unwrap().get() >= 2 {
        assert_eq!(
            outcome & 7,
            5,
            "parallel hot-tail merge did not complete: {outcome}"
        );
    }
    for statement in [
        "SELECT SUM(b * -(-(-9223372036854775808))) FROM sample WHERE b=0",
        "SELECT b,SUM(b * -(-(-9223372036854775808))) FROM sample WHERE b=0 GROUP BY b",
        "SELECT SUM(price + b * -(-(-9223372036854775808))) FROM sample WHERE b=0",
    ] {
        let actual = session.execute(statement, &[], false).unwrap_err();
        let guard = with_knobs(ExecutionKnobs {
            disable_batch_aggregate: true,
            ..Default::default()
        });
        let expected = session.execute(statement, &[], false).unwrap_err();
        drop(guard);
        assert_eq!(actual.code, 1064, "{statement}");
        assert_eq!(
            (actual.code, actual.state, actual.message),
            (expected.code, expected.state, expected.message)
        );
    }
    // Many cold blocks contribute zero to the same decimal accumulator.
    let statement = "SELECT b,SUM(price * 0.00) FROM sample WHERE b=0 GROUP BY b";
    PARALLEL_GROUP_BUDGET.with(|slot| slot.set(Some(4096)));
    let actual = sql(&mut session, statement);
    let outcome = PARALLEL_OUTCOME.with(|slot| slot.get());
    PARALLEL_GROUP_BUDGET.with(|slot| slot.set(None));
    let guard = with_knobs(ExecutionKnobs {
        disable_batch_aggregate: true,
        ..Default::default()
    });
    let expected = sql(&mut session, statement);
    drop(guard);
    assert_eq!(actual.rows, expected.rows);
    if requested >= 2 && std::thread::available_parallelism().unwrap().get() >= 2 {
        assert_eq!(outcome & 7, 5, "parallel merge did not complete: {outcome}");
    }
    if requested >= 2 && std::thread::available_parallelism().unwrap().get() >= 2 {
        assert!(
            count_threads >= 2,
            "parallel count only used {count_threads} workers"
        );
        assert!(count_complete, "parallel count did not complete");
        assert!(count_stats.blocks_total >= 32);
        if requested >= 8 && std::thread::available_parallelism().unwrap().get() >= 8 {
            assert!(
                count_stats.blocks_total > cold_blocks as usize,
                "retry reads were not counted: {count_stats:?}"
            );
        }
    } else {
        assert_eq!(count_threads, 0);
    }
    eprintln!(
        "count workers_limit={requested} attempted_workers={attempted_threads} completed_workers={count_threads} elapsed={count_elapsed:?} workers1={one_worker_elapsed:?} scalar={scalar_count_elapsed:?}"
    );
    PARALLEL_COUNT_THREADS.with(|slot| slot.set(0));
    PARALLEL_COUNT_COMPLETED_THREADS.with(|slot| slot.set(0));
    PARALLEL_COUNT_COMPLETE.with(|slot| slot.set(false));
    let guard = with_knobs(ExecutionKnobs {
        disable_block_pruning: true,
        ..Default::default()
    });
    let guarded = sql(
        &mut session,
        "SELECT COUNT(*), COUNT(a), COUNT(price) FROM sample",
    )
    .rows;
    drop(guard);
    assert_eq!(guarded, count);
    assert_eq!(PARALLEL_COUNT_THREADS.with(|slot| slot.get()), 0);

    for statement in [
        "SELECT a,COUNT(*),COUNT(price) FROM sample GROUP BY a",
        "SELECT a,b,COUNT(*),COUNT(a),COUNT(price) FROM sample GROUP BY a,b",
        "SELECT a,b,COUNT(*),COUNT(a),COUNT(price) FROM sample GROUP BY a,b ORDER BY a,b",
    ] {
        PARALLEL_COUNT_THREADS.with(|slot| slot.set(0));
        PARALLEL_COUNT_COMPLETED_THREADS.with(|slot| slot.set(0));
        PARALLEL_COUNT_COMPLETE.with(|slot| slot.set(false));
        reset_stats();
        let started = std::time::Instant::now();
        let parallel = sql(&mut session, statement);
        let parallel_elapsed = started.elapsed();
        let threads = PARALLEL_COUNT_COMPLETED_THREADS.with(|slot| slot.get());
        let group_outcome = PARALLEL_OUTCOME.with(|slot| slot.get());
        let stats = snapshot_stats();
        PARALLEL_COUNT_TEST_LIMIT.with(|slot| slot.set(Some(1)));
        let started = std::time::Instant::now();
        let serial = sql(&mut session, statement);
        let serial_elapsed = started.elapsed();
        let guard = with_knobs(ExecutionKnobs {
            disable_batch_aggregate: true,
            ..Default::default()
        });
        PARALLEL_COUNT_THREADS.with(|slot| slot.set(0));
        PARALLEL_COUNT_COMPLETED_THREADS.with(|slot| slot.set(0));
        PARALLEL_COUNT_COMPLETE.with(|slot| slot.set(false));
        let started = std::time::Instant::now();
        let scalar = sql(&mut session, statement);
        let scalar_elapsed = started.elapsed();
        assert_eq!(
            PARALLEL_COUNT_THREADS.with(|slot| slot.get()),
            0,
            "guard: {statement}"
        );
        assert_eq!(
            PARALLEL_OUTCOME.with(|slot| slot.get()),
            0,
            "guard outcome: {statement}"
        );
        drop(guard);
        PARALLEL_COUNT_TEST_LIMIT.with(|slot| slot.set(None));
        assert_eq!(
            serde_json::to_vec(&parallel).unwrap(),
            serde_json::to_vec(&serial).unwrap(),
            "{statement}"
        );
        assert_eq!(
            serde_json::to_vec(&parallel).unwrap(),
            serde_json::to_vec(&scalar).unwrap(),
            "{statement}"
        );
        assert!(parallel.rows.iter().any(|row| row[0] == Cell::Null));
        if requested >= 2 && std::thread::available_parallelism().unwrap().get() >= 2 {
            assert!(threads >= 2, "group count only used {threads} workers");
            assert_eq!(group_outcome & 7, 5, "group count did not complete");
            assert!(stats.blocks_total >= 32 && stats.batch_agg_batches > 0);
        }
        eprintln!(
            "group count actual_workers={threads} elapsed={parallel_elapsed:?} workers1={serial_elapsed:?} scalar={scalar_elapsed:?}: {statement}"
        );
    }
    for statement in [
        "SELECT a,COUNT(a + 1) FROM sample GROUP BY a",
        "SELECT COUNT(a + 1) FROM sample",
        "SELECT label,category,SUM(price),SUM(quantity),SUM(price * (1 - factor)),SUM(price * (1 - factor) * (1 + factor)),AVG(price),AVG(quantity),COUNT(*),COUNT(price) FROM sample GROUP BY label,category",
        "SELECT day_col,COUNT(*),SUM(price),AVG(price) FROM sample GROUP BY day_col",
        "SELECT label,category,COUNT(*),COUNT(price) FROM sample GROUP BY label,category",
        "SELECT label,category,day_col,COUNT(*),SUM(price) FROM sample GROUP BY label,category,day_col",
        "SELECT label,COUNT(*),SUM(price * (1 - factor)) FROM sample WHERE id < 0 GROUP BY label",
        "SELECT label,COUNT(*),SUM(id + 1),SUM((id + 1) * 2),AVG(a + 1) FROM sample GROUP BY label",
        "SELECT label,COUNT(*),SUM(price * (id + 1)),AVG(price * (a + 1)) FROM sample GROUP BY label",
        "SELECT COUNT(*),COUNT(a),SUM(a),AVG(a),MIN(a),MAX(a),SUM(price * factor),AVG(price),MIN(price),MAX(price) FROM sample",
        "SELECT a,b,COUNT(*),COUNT(a),SUM(id),AVG(id),MIN(id),MAX(id),SUM(price * factor),AVG(price),MIN(price),MAX(price) FROM sample GROUP BY a,b",
        "SELECT a,b,COUNT(*),SUM(a),AVG(a),SUM(price * factor),AVG(price) FROM sample GROUP BY a,b",
        "SELECT COUNT(*),COUNT(a),COUNT(price) FROM sample WHERE a >= 2 AND price >= 10.00",
        "SELECT COUNT(*) FROM sample WHERE sample.a >= 2",
        "SELECT a,b,COUNT(*) FROM sample WHERE id > 0 GROUP BY a,b",
        "SELECT COUNT(*),SUM(a),AVG(a),MIN(a),MAX(a),SUM(price * factor),AVG(price),MIN(price),MAX(price) FROM sample WHERE a >= 2 AND price >= 10.00",
        "SELECT a,b,COUNT(*),SUM(id),AVG(id),MIN(id),MAX(id),SUM(price * factor),AVG(price),MIN(price),MAX(price) FROM sample WHERE a >= 2 AND price >= 10.00 GROUP BY a,b",
        "SELECT COUNT(*),SUM(a),AVG(a),MIN(a),MAX(a),SUM(price * factor),AVG(price) FROM sample WHERE day_col=DATE '1994-01-01' AND price >= 10.00",
        "SELECT COUNT(*),SUM(id) FROM sample WHERE day_col=DATE '1994-01-01'",
        "SELECT COUNT(*),SUM(id) FROM sample WHERE price >= 10.00",
        "SELECT COUNT(*),SUM(id),SUM(price * factor) FROM sample WHERE a=99 OR b=99",
        "SELECT COUNT(*),SUM(id),SUM(price * factor) FROM sample WHERE a=99 OR id=7",
        "SELECT COUNT(*),SUM(id) FROM sample WHERE u > 9223372036854775807",
        "SELECT COUNT(*),SUM(id) FROM sample WHERE u <= 9223372036854775807",
        "SELECT COUNT(*),SUM(id) FROM sample WHERE u = 0",
        "SELECT COUNT(*),SUM(id) FROM sample WHERE u >= 0",
        "SELECT COUNT(*),SUM(id) FROM sample WHERE a < 0",
        "SELECT COUNT(*),SUM(id) FROM sample WHERE 0 < u",
        "SELECT COUNT(*),SUM(id) FROM sample WHERE u IS NULL OR a = 2",
        "SELECT COUNT(*),SUM(id) FROM sample WHERE u IS NOT NULL AND a != 2",
        "SELECT COUNT(*),SUM(id) FROM sample WHERE a + 0 >= 2",
        "SELECT COUNT(*),SUM(id) FROM sample WHERE a = 1 OR b = 2 OR id = 3",
    ] {
        // Arithmetic on a column retains the ordinary path.
        let expects_parallel = !statement.contains("a + 0");
        let reorder = statement.starts_with("SELECT label,category,SUM(price),SUM(quantity)");
        PARALLEL_AGGREGATE_REORDERED.with(|slot| slot.set(false));
        PARALLEL_AGGREGATE_FORCE_REORDER.with(|slot| slot.set(reorder));
        PARALLEL_AGGREGATE_PRODUCTIVE_THREADS.with(|slot| slot.set(0));
        PARALLEL_COUNT_THREADS.with(|slot| slot.set(0));
        PARALLEL_COUNT_COMPLETED_THREADS.with(|slot| slot.set(0));
        PARALLEL_COUNT_COMPLETE.with(|slot| slot.set(false));
        reset_stats();
        PARALLEL_AGGREGATE_ATTEMPTS.with(|slot| slot.borrow_mut().clear());
        let started = std::time::Instant::now();
        let parallel = sql(&mut session, statement);
        PARALLEL_AGGREGATE_FORCE_REORDER.with(|slot| slot.set(false));
        let productive = PARALLEL_AGGREGATE_PRODUCTIVE_THREADS.with(|slot| slot.get());
        let parallel_elapsed = started.elapsed();
        if statement.starts_with("SELECT a,b,COUNT(*),SUM(id)")
            && requested >= 2
            && std::thread::available_parallelism().unwrap().get() >= 2
        {
            PARALLEL_AGGREGATE_ATTEMPTS.with(|slot| {
                let attempts = slot.borrow();
                assert!(!attempts.is_empty());
                for (spawned, exited, _) in attempts.iter() {
                    assert!(*spawned <= requested);
                    assert_eq!(spawned, exited);
                }
                assert!(attempts.last().unwrap().2.iter().any(|count| *count > 1));
            });
        }
        let threads = PARALLEL_COUNT_COMPLETED_THREADS.with(|slot| slot.get());
        let parallel_stats = snapshot_stats();
        let parallel_outcome = PARALLEL_OUTCOME.with(|slot| slot.get());
        PARALLEL_COUNT_TEST_LIMIT.with(|slot| slot.set(Some(1)));
        PARALLEL_COUNT_THREADS.with(|slot| slot.set(0));
        PARALLEL_COUNT_COMPLETED_THREADS.with(|slot| slot.set(0));
        PARALLEL_COUNT_COMPLETE.with(|slot| slot.set(false));
        reset_stats();
        let started = std::time::Instant::now();
        let serial = sql(&mut session, statement);
        let serial_elapsed = started.elapsed();
        if requested > 0 {
            assert_eq!(
                PARALLEL_COUNT_THREADS.with(|slot| slot.get()),
                usize::from(expects_parallel),
                "single worker: {statement}"
            );
            assert_eq!(
                PARALLEL_OUTCOME.with(|slot| slot.get()),
                if expects_parallel { 5 } else { 0 },
                "single worker outcome: {statement}"
            );
        }
        let guard = with_knobs(ExecutionKnobs {
            disable_batch_aggregate: true,
            ..Default::default()
        });
        PARALLEL_COUNT_THREADS.with(|slot| slot.set(0));
        PARALLEL_COUNT_COMPLETED_THREADS.with(|slot| slot.set(0));
        PARALLEL_COUNT_COMPLETE.with(|slot| slot.set(false));
        let started = std::time::Instant::now();
        let scalar = sql(&mut session, statement);
        let scalar_elapsed = started.elapsed();
        assert_eq!(
            PARALLEL_COUNT_THREADS.with(|slot| slot.get()),
            0,
            "guard: {statement}"
        );
        assert_eq!(
            PARALLEL_OUTCOME.with(|slot| slot.get()),
            0,
            "guard outcome: {statement}"
        );
        drop(guard);
        PARALLEL_COUNT_TEST_LIMIT.with(|slot| slot.set(None));
        assert_eq!(
            serde_json::to_vec(&parallel).unwrap(),
            serde_json::to_vec(&serial).unwrap(),
            "{statement}"
        );
        assert_eq!(
            serde_json::to_vec(&parallel).unwrap(),
            serde_json::to_vec(&scalar).unwrap(),
            "{statement}"
        );
        if statement.starts_with("SELECT a,b,COUNT(*),SUM(a)") {
            assert!(
                parallel.rows.iter().any(|row| row[0] == Cell::Null
                    && row[3] == Cell::Null
                    && row[4] == Cell::Null)
            );
        }
        if expects_parallel
            && requested >= 2
            && std::thread::available_parallelism().unwrap().get() >= 2
        {
            if reorder {
                assert!(PARALLEL_AGGREGATE_REORDERED.with(|slot| slot.get()));
                assert!(
                    productive >= 2,
                    "only {productive} workers produced cold batches"
                );
            }
            assert!(
                threads >= 2,
                "aggregate only used {threads} workers: {statement}; outcome={parallel_outcome}, stats={parallel_stats:?}"
            );
            assert_eq!(
                parallel_outcome & 7,
                5,
                "parallel path did not complete: {statement}"
            );
            assert_eq!(parallel_stats.batch_agg_fallbacks, 0, "{statement}");
        } else if !expects_parallel {
            assert_eq!(threads, 0, "unexpected worker statistics: {statement}");
            assert_eq!(
                parallel_outcome, 0,
                "unexpected parallel outcome: {statement}"
            );
            eprintln!(
                "sequential fallback batches={} fallbacks={}: {statement}",
                parallel_stats.batch_agg_batches, parallel_stats.batch_agg_fallbacks
            );
        }
        eprintln!(
            "mixed aggregate actual_workers={threads} elapsed={parallel_elapsed:?} workers1={serial_elapsed:?} scalar={scalar_elapsed:?}: {statement}"
        );
    }
    // The first manually sealed block contributes -1. The next block's
    // maximum + 1 overflows locally, but its serial prefix is valid.
    PARALLEL_OUTCOME.with(|slot| slot.set(0));
    let prefix_result = sql(&mut session, "SELECT SUM(prefix_probe) FROM sample");
    let prefix_outcome = PARALLEL_OUTCOME.with(|slot| slot.get());
    let guard = with_knobs(ExecutionKnobs {
        disable_batch_aggregate: true,
        ..Default::default()
    });
    let prefix_scalar = sql(&mut session, "SELECT SUM(prefix_probe) FROM sample");
    drop(guard);
    assert_eq!(
        serde_json::to_vec(&prefix_result).unwrap(),
        serde_json::to_vec(&prefix_scalar).unwrap()
    );
    assert_eq!(prefix_result.rows[0][0], Cell::Decimal("9".repeat(38)));
    if requested >= 2 && std::thread::available_parallelism().unwrap().get() >= 2 {
        assert_eq!(prefix_outcome & 3, 3, "local decimal prefix did not retry");
    }
    if requested >= 4 && std::thread::available_parallelism().unwrap().get() >= 4 {
        let statement = "SELECT label,category,SUM(price),SUM(quantity),SUM(price * (1 - factor)),SUM(price * (1 - factor) * (1 + factor)),AVG(price),AVG(quantity),COUNT(*),COUNT(price) FROM sample GROUP BY label,category";
        PARALLEL_COUNT_TEST_LIMIT.with(|slot| slot.set(Some(4)));
        PARALLEL_AGGREGATE_TOTAL_BUDGET.with(|slot| slot.set(Some(200_000)));
        PARALLEL_COUNT_COMPLETED_THREADS.with(|slot| slot.set(0));
        let retried = sql(&mut session, statement);
        let outcome = PARALLEL_OUTCOME.with(|slot| slot.get());
        let completed = PARALLEL_COUNT_COMPLETED_THREADS.with(|slot| slot.get());
        PARALLEL_AGGREGATE_TOTAL_BUDGET.with(|slot| slot.set(None));
        PARALLEL_COUNT_TEST_LIMIT.with(|slot| slot.set(None));
        let guard = with_knobs(ExecutionKnobs {
            disable_batch_aggregate: true,
            ..Default::default()
        });
        let expected = sql(&mut session, statement);
        drop(guard);
        assert_eq!(
            serde_json::to_vec(&retried).unwrap(),
            serde_json::to_vec(&expected).unwrap()
        );
        assert_eq!(outcome & 23, 21, "4-to-2 retry did not complete: {outcome}");
        assert_eq!(completed, 2);
        eprintln!(
            "observed aggregate retry workers=4->2 outcome={outcome} completed_workers={completed}"
        );
    }
    // The same SQL is run through the normal entry and the forced original
    // row path, over sealed blocks plus the update/delete and hot insert above.
    let q6_shape = "SELECT SUM(price * factor) AS revenue FROM sample WHERE day_col >= DATE '1994-01-01' AND day_col < DATE '1994-01-01' + INTERVAL '1' YEAR AND factor BETWEEN 0.03 - 0.01 AND 0.03 + 0.01 AND quantity < 24";
    for statement in [
        q6_shape,
        "SELECT SUM(price * factor) AS revenue FROM sample WHERE day_col >= DATE '1994-01-02' AND day_col < DATE '1994-01-01' + INTERVAL '1' YEAR AND factor BETWEEN 0.03 - 0.01 AND 0.03 + 0.01 AND quantity < 24",
        "SELECT SUM(price * factor) AS revenue FROM sample WHERE day_col >= DATE '1993-01-01' AND day_col < DATE '1994-01-01' AND factor BETWEEN 0.03 - 0.01 AND 0.03 + 0.01 AND quantity < 24",
    ] {
        PARALLEL_AGGREGATE_PRODUCTIVE_THREADS.with(|slot| slot.set(0));
        let actual = sql(&mut session, statement);
        let outcome = PARALLEL_OUTCOME.with(|slot| slot.get());
        let productive = PARALLEL_AGGREGATE_PRODUCTIVE_THREADS.with(|slot| slot.get());
        let guard = with_knobs(ExecutionKnobs {
            disable_batch_aggregate: true,
            ..Default::default()
        });
        let expected = sql(&mut session, statement);
        drop(guard);
        assert_eq!(
            serde_json::to_vec(&actual).unwrap(),
            serde_json::to_vec(&expected).unwrap(),
            "{statement}"
        );
        if statement == q6_shape
            && requested >= 2
            && std::thread::available_parallelism().unwrap().get() >= 2
        {
            assert_eq!(outcome & 7, 5, "Q6-shaped scan did not complete");
            assert!(
                productive >= 2,
                "only {productive} workers produced cold batches"
            );
            eprintln!(
                "Q6-shaped productive cold workers={productive}, outcome={outcome}, result={:?}",
                actual.rows
            );
        }
    }
    PARALLEL_COUNT_BUDGET.with(|slot| slot.set(Some(1)));
    let budget_result = sql(&mut session, q6_shape);
    let budget_outcome = PARALLEL_OUTCOME.with(|slot| slot.get());
    PARALLEL_COUNT_BUDGET.with(|slot| slot.set(None));
    let guard = with_knobs(ExecutionKnobs {
        disable_batch_aggregate: true,
        ..Default::default()
    });
    let expected = sql(&mut session, q6_shape);
    drop(guard);
    assert_eq!(
        serde_json::to_vec(&budget_result).unwrap(),
        serde_json::to_vec(&expected).unwrap()
    );
    if requested >= 2 && std::thread::available_parallelism().unwrap().get() >= 2 {
        assert_eq!(budget_outcome & 11, 11);
        PARALLEL_COUNT_CANCEL.with(|slot| slot.set(true));
        let error = session.execute(q6_shape, &[], false).unwrap_err();
        PARALLEL_COUNT_CANCEL.with(|slot| slot.set(false));
        assert_eq!(error.code, 1317);
        session.cancel.store(false, Ordering::Release);
    }
    let error_sql = "SELECT SUM(price * factor) FROM sample WHERE day_col < DATE '1993-01-01' AND factor BETWEEN 1.00 AND (1 / 0)";
    let actual_error = session.execute(error_sql, &[], false).unwrap_err();
    let guard = with_knobs(ExecutionKnobs {
        disable_batch_aggregate: true,
        ..Default::default()
    });
    let expected_error = session.execute(error_sql, &[], false).unwrap_err();
    drop(guard);
    assert_eq!(
        (actual_error.code, actual_error.state, actual_error.message),
        (
            expected_error.code,
            expected_error.state,
            expected_error.message
        )
    );
    // Aligning a large value to this scale cannot fit i128; discard the
    // parallel attempt before retrying the ordinary path.
    let wide_scale = "SELECT COUNT(*), SUM(price * factor) FROM sample WHERE quantity > 0.0000000000000000000000000000000000001";
    let actual = sql(&mut session, wide_scale);
    let outcome = PARALLEL_OUTCOME.with(|slot| slot.get());
    let guard = with_knobs(ExecutionKnobs {
        disable_batch_aggregate: true,
        ..Default::default()
    });
    let expected = sql(&mut session, wide_scale);
    drop(guard);
    assert_eq!(
        serde_json::to_vec(&actual).unwrap(),
        serde_json::to_vec(&expected).unwrap()
    );
    if requested >= 2 && std::thread::available_parallelism().unwrap().get() >= 2 {
        assert_eq!(outcome & 3, 3, "wide scale did not retry sequentially");
    }
    // OR is not a block-pruning predicate. This isolates late materialization:
    // every block is visited, but payload objects are read only on a hit.
    let byte_baseline = "SELECT COUNT(*),SUM(id),SUM(price * factor) FROM sample";
    reset_stats();
    sql(&mut session, byte_baseline);
    let all_bytes = snapshot_stats().column_bytes_read;
    for statement in [
        "SELECT COUNT(*),SUM(id),SUM(price * factor) FROM sample WHERE a=99 OR b=99",
        "SELECT COUNT(*),SUM(id),SUM(price * factor) FROM sample WHERE a=99 OR id=7",
    ] {
        PARALLEL_COUNT_THREADS.with(|slot| slot.set(0));
        PARALLEL_COUNT_COMPLETED_THREADS.with(|slot| slot.set(0));
        PARALLEL_COUNT_COMPLETE.with(|slot| slot.set(false));
        reset_stats();
        let result = sql(&mut session, statement);
        let stats = snapshot_stats();
        assert_eq!(PARALLEL_OUTCOME.with(|slot| slot.get()) & 7, 5);
        assert_eq!(stats.blocks_pruned, 0);
        assert!(
            stats.column_bytes_read < all_bytes,
            "{} vs {}",
            stats.column_bytes_read,
            all_bytes
        );
        if requested >= 2 && std::thread::available_parallelism().unwrap().get() >= 2 {
            assert!(PARALLEL_COUNT_THREADS.with(|slot| slot.get()) >= 2);
        }
        eprintln!(
            "filtered bytes={} baseline={} count={:?}: {statement}",
            stats.column_bytes_read, all_bytes, result.rows[0][0]
        );
    }
    PARALLEL_COUNT_THREADS.with(|slot| slot.set(0));
    PARALLEL_COUNT_COMPLETED_THREADS.with(|slot| slot.set(0));
    PARALLEL_COUNT_COMPLETE.with(|slot| slot.set(false));
    reset_stats();
    let pruned = sql(
        &mut session,
        "SELECT COUNT(*),SUM(price * factor) FROM sample WHERE a=99",
    );
    let prune_stats = snapshot_stats();
    assert_eq!(pruned.rows[0][0], Cell::Int(0));
    assert_eq!(PARALLEL_OUTCOME.with(|slot| slot.get()) & 7, 5);
    assert!(prune_stats.blocks_pruned > 0);
    if requested >= 2 && std::thread::available_parallelism().unwrap().get() >= 2 {
        assert!(PARALLEL_COUNT_THREADS.with(|slot| slot.get()) >= 2);
    }
    let filtered_budget = "SELECT COUNT(*),SUM(price * factor) FROM sample WHERE a >= 2";
    PARALLEL_COUNT_BUDGET.with(|slot| slot.set(Some(1)));
    reset_stats();
    let budget_result = sql(&mut session, filtered_budget);
    let budget_outcome = PARALLEL_OUTCOME.with(|slot| slot.get());
    PARALLEL_COUNT_BUDGET.with(|slot| slot.set(None));
    let guard = with_knobs(ExecutionKnobs {
        disable_batch_aggregate: true,
        ..Default::default()
    });
    let budget_scalar = sql(&mut session, filtered_budget);
    drop(guard);
    assert_eq!(
        serde_json::to_vec(&budget_result).unwrap(),
        serde_json::to_vec(&budget_scalar).unwrap()
    );
    if requested >= 2 && std::thread::available_parallelism().unwrap().get() >= 2 {
        assert_eq!(
            budget_outcome & 11,
            11,
            "scan budget did not trigger fallback"
        );
    }
    let mixed = "SELECT label,category,COUNT(*),SUM(id),AVG(price),SUM(price * (1 - factor)) FROM sample WHERE a >= 2 GROUP BY label,category";
    PARALLEL_COUNT_THREADS.with(|slot| slot.set(0));
    PARALLEL_COUNT_COMPLETED_THREADS.with(|slot| slot.set(0));
    PARALLEL_COUNT_COMPLETE.with(|slot| slot.set(false));
    PARALLEL_GROUP_BUDGET.with(|slot| slot.set(Some(1)));
    reset_stats();
    let fallback = sql(&mut session, mixed);
    let fallback_outcome = PARALLEL_OUTCOME.with(|slot| slot.get());
    PARALLEL_GROUP_BUDGET.with(|slot| slot.set(None));
    let guard = with_knobs(ExecutionKnobs {
        disable_batch_aggregate: true,
        ..Default::default()
    });
    let expected = sql(&mut session, mixed);
    drop(guard);
    assert_eq!(
        serde_json::to_vec(&fallback).unwrap(),
        serde_json::to_vec(&expected).unwrap()
    );
    if requested >= 2 && std::thread::available_parallelism().unwrap().get() >= 2 {
        assert!(PARALLEL_COUNT_THREADS.with(|slot| slot.get()) > 0);
        assert_eq!(
            fallback_outcome & 19,
            19,
            "group budget did not trigger fallback"
        );
        PARALLEL_COUNT_CANCEL.with(|slot| slot.set(true));
        let error = session.execute(mixed, &[], false).unwrap_err();
        PARALLEL_COUNT_CANCEL.with(|slot| slot.set(false));
        assert_eq!(error.code, 1317);
        session.cancel.store(false, Ordering::Release);
    }
    PARALLEL_COUNT_THREADS.with(|slot| slot.set(0));
    PARALLEL_COUNT_COMPLETED_THREADS.with(|slot| slot.set(0));
    PARALLEL_COUNT_COMPLETE.with(|slot| slot.set(false));
    reset_stats();
    PARALLEL_GROUP_BUDGET.with(|slot| slot.set(Some(1)));
    let fallback = sql(
        &mut session,
        "SELECT a,b,COUNT(*),COUNT(price) FROM sample GROUP BY a,b",
    )
    .rows;
    PARALLEL_GROUP_BUDGET.with(|slot| slot.set(None));
    if requested >= 2 && std::thread::available_parallelism().unwrap().get() >= 2 {
        assert!(PARALLEL_COUNT_THREADS.with(|slot| slot.get()) > 0);
        assert_eq!(
            PARALLEL_OUTCOME.with(|slot| slot.get()) & 19,
            19,
            "group budget did not trigger fallback"
        );
    }
    let guard = with_knobs(ExecutionKnobs {
        disable_batch_aggregate: true,
        ..Default::default()
    });
    let scalar = sql(
        &mut session,
        "SELECT a,b,COUNT(*),COUNT(price) FROM sample GROUP BY a,b",
    )
    .rows;
    drop(guard);
    assert_eq!(fallback, scalar);
    if requested >= 2 && std::thread::available_parallelism().unwrap().get() >= 2 {
        PARALLEL_COUNT_CANCEL.with(|slot| slot.set(true));
        let error = session
            .execute("SELECT a,b,COUNT(*) FROM sample GROUP BY a,b", &[], false)
            .unwrap_err();
        PARALLEL_COUNT_CANCEL.with(|slot| slot.set(false));
        assert_eq!(error.code, 1317);
        session.cancel.store(false, Ordering::Release);
    }
    PARALLEL_COUNT_THREADS.with(|slot| slot.set(0));
    PARALLEL_COUNT_COMPLETED_THREADS.with(|slot| slot.set(0));
    PARALLEL_COUNT_COMPLETE.with(|slot| slot.set(false));
    let guard = with_knobs(ExecutionKnobs {
        disable_block_pruning: true,
        ..Default::default()
    });
    let guarded = sql(
        &mut session,
        "SELECT a,b,COUNT(*),COUNT(price) FROM sample GROUP BY a,b",
    )
    .rows;
    drop(guard);
    assert_eq!(guarded, scalar);
    assert_eq!(PARALLEL_COUNT_THREADS.with(|slot| slot.get()), 0);
    for statement in [
        "SELECT a,b,COUNT(*) FROM sample WHERE id+0 > 0 GROUP BY a,b",
        "SELECT COUNT(*) FROM sample WHERE a >= 2 AND (SELECT 1)=1",
        "SELECT a,b,COUNT(DISTINCT id) FROM sample GROUP BY a,b",
        "SELECT price,COUNT(*) FROM sample GROUP BY price",
    ] {
        PARALLEL_COUNT_THREADS.with(|slot| slot.set(0));
        PARALLEL_COUNT_COMPLETED_THREADS.with(|slot| slot.set(0));
        PARALLEL_COUNT_COMPLETE.with(|slot| slot.set(false));
        sql(&mut session, statement);
        assert_eq!(
            PARALLEL_COUNT_THREADS.with(|slot| slot.get()),
            0,
            "{statement}"
        );
    }

    sql(&mut session, "BEGIN");
    sql(&mut session, "UPDATE sample SET a=NULL WHERE id=10");
    sql(&mut session, "DELETE FROM sample WHERE id=12");
    PARALLEL_COUNT_THREADS.with(|slot| slot.set(0));
    PARALLEL_COUNT_COMPLETED_THREADS.with(|slot| slot.set(0));
    PARALLEL_COUNT_COMPLETE.with(|slot| slot.set(false));
    let private_counts = sql(
        &mut session,
        "SELECT COUNT(*), COUNT(a), COUNT(price) FROM sample",
    )
    .rows;
    assert_eq!(PARALLEL_COUNT_THREADS.with(|slot| slot.get()), 0);
    let guard = with_knobs(ExecutionKnobs {
        disable_batch_aggregate: true,
        ..Default::default()
    });
    let private_scalar = sql(
        &mut session,
        "SELECT COUNT(*), COUNT(a), COUNT(price) FROM sample",
    )
    .rows;
    drop(guard);
    assert_eq!(private_counts, private_scalar);
    assert_eq!(private_counts[0][0], Cell::Int(59_999));
    PARALLEL_COUNT_THREADS.with(|slot| slot.set(0));
    PARALLEL_COUNT_COMPLETED_THREADS.with(|slot| slot.set(0));
    PARALLEL_COUNT_COMPLETE.with(|slot| slot.set(false));
    let private_filtered_sql = "SELECT COUNT(*),SUM(price * factor) FROM sample WHERE a >= 2";
    let private_filtered = sql(&mut session, private_filtered_sql);
    assert_eq!(PARALLEL_COUNT_THREADS.with(|slot| slot.get()), 0);
    let guard = with_knobs(ExecutionKnobs {
        disable_batch_aggregate: true,
        ..Default::default()
    });
    let private_filtered_scalar = sql(&mut session, private_filtered_sql);
    drop(guard);
    assert_eq!(
        serde_json::to_vec(&private_filtered).unwrap(),
        serde_json::to_vec(&private_filtered_scalar).unwrap()
    );
    PARALLEL_COUNT_THREADS.with(|slot| slot.set(0));
    let private_q6 = sql(&mut session, q6_shape);
    assert_eq!(PARALLEL_COUNT_THREADS.with(|slot| slot.get()), 0);
    let guard = with_knobs(ExecutionKnobs {
        disable_batch_aggregate: true,
        ..Default::default()
    });
    let private_q6_scalar = sql(&mut session, q6_shape);
    drop(guard);
    assert_eq!(
        serde_json::to_vec(&private_q6).unwrap(),
        serde_json::to_vec(&private_q6_scalar).unwrap()
    );
    sql(&mut session, "ROLLBACK");
    let statements = [
        "SELECT COUNT(*), COUNT(a), SUM(id), AVG(id), MIN(id), MAX(id), SUM(price * factor), AVG(price) FROM sample",
        "SELECT a,b,COUNT(*),COUNT(price),SUM(id),MIN(price),MAX(price),SUM(price * factor),AVG(price) FROM sample GROUP BY a,b ORDER BY a,b",
    ];
    for statement in statements {
        reset_stats();
        let started = std::time::Instant::now();
        let actual = sql(&mut session, statement).rows;
        let batch_elapsed = started.elapsed();
        let stats = snapshot_stats();
        assert!(stats.blocks_total >= 32);
        assert!(stats.batch_agg_batches > 0);
        if statement == statements[0] {
            assert_eq!(actual[0][0], Cell::Int(60_000));
            assert_eq!(actual[0][2], Cell::Int(1_800_029_989));
        }
        let guard = with_knobs(ExecutionKnobs {
            disable_batch_aggregate: true,
            ..Default::default()
        });
        let started = std::time::Instant::now();
        let expected = sql(&mut session, statement).rows;
        let scalar_elapsed = started.elapsed();
        drop(guard);
        assert_eq!(
            serde_json::to_vec(&actual).unwrap(),
            serde_json::to_vec(&expected).unwrap(),
            "{statement}"
        );
        eprintln!(
            "cold SQL blocks={cold_blocks} manual_seals={blocks} batch={batch_elapsed:?} scalar={scalar_elapsed:?}: {statement}"
        );
    }
    let overflow_sql = "SELECT SUM(id + 9223372036854775807) FROM sample";
    let actual = session.execute(overflow_sql, &[], false).unwrap_err();
    let guard = with_knobs(ExecutionKnobs {
        disable_batch_aggregate: true,
        ..Default::default()
    });
    let expected = session.execute(overflow_sql, &[], false).unwrap_err();
    drop(guard);
    assert_eq!((actual.code, actual.state), (expected.code, expected.state));
    sql(
        &mut session,
        "UPDATE sample SET a=9223372036854775807 WHERE id=10",
    );
    for overflow_parallel_sql in [
        "SELECT COUNT(*),SUM(a),AVG(a) FROM sample",
        "SELECT COUNT(*),SUM(a),AVG(a) FROM sample WHERE a >= 0",
    ] {
        PARALLEL_COUNT_THREADS.with(|slot| slot.set(0));
        PARALLEL_COUNT_COMPLETED_THREADS.with(|slot| slot.set(0));
        PARALLEL_COUNT_COMPLETE.with(|slot| slot.set(false));
        reset_stats();
        PARALLEL_OUTCOME.with(|slot| slot.set(0));
        let parallel_error = session
            .execute(overflow_parallel_sql, &[], false)
            .unwrap_err();
        let overflow_outcome = PARALLEL_OUTCOME.with(|slot| slot.get());
        let guard = with_knobs(ExecutionKnobs {
            disable_batch_aggregate: true,
            ..Default::default()
        });
        let scalar_error = session
            .execute(overflow_parallel_sql, &[], false)
            .unwrap_err();
        drop(guard);
        assert_eq!(
            (
                parallel_error.code,
                &parallel_error.state,
                &parallel_error.message
            ),
            (
                scalar_error.code,
                &scalar_error.state,
                &scalar_error.message
            )
        );
        if requested >= 2 && std::thread::available_parallelism().unwrap().get() >= 2 {
            assert!(PARALLEL_COUNT_THREADS.with(|slot| slot.get()) >= 2);
            assert_eq!(
                overflow_outcome & 3,
                3,
                "overflow did not retry sequentially"
            );
        }
    }
    session.cancel.store(true, Ordering::Release);
    let error = session.execute(statements[0], &[], false).unwrap_err();
    assert_eq!(error.code, 1317);
    session.cancel.store(false, Ordering::Release);
    PARALLEL_COUNT_TEST_ENABLED.with(|slot| slot.set(false));
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn sql_aggregate_pushes_safe_filter_into_cold_scan() {
    let _legacy = crate::execute::route::with_legacy_mode();
    use crate::engine::Engine;
    use crate::exec_guard::{ExecutionKnobs, reset_stats, snapshot_stats, with_knobs};
    use crate::storage::View;
    use crate::storage::column_layout::{SealBudget, try_auto_seal_table};

    let path = std::env::temp_dir().join(format!(
        "mors-sql-late-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = Engine::open_column_candidate(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    let sql = |session: &mut crate::engine::Session, statement: &str| {
        session
            .execute(statement, &[], false)
            .unwrap_or_else(|error| panic!("{statement}: {error:?}"))
    };
    sql(
        &mut session,
        "CREATE TABLE sample(a INT, b INT, disc INT, wide_val INT)",
    );
    sql(
        &mut session,
        "CREATE TABLE decimal_sample(day_col DATE, disc DECIMAL(8,2), flag INT, wide_val DECIMAL(15,2))",
    );
    for start in (0..1024).step_by(128) {
        let values = (start..start + 128)
            .map(|i| {
                let b = if i == 100 { "NULL" } else { "1" };
                format!("({i},{b},1,{})", i * 13)
            })
            .collect::<Vec<_>>()
            .join(",");
        sql(&mut session, &format!("INSERT INTO sample VALUES {values}"));
        let decimal_values = (start..start + 128)
            .map(|i| format!("('2020-01-01',1.00,{i},{}.00)", i * 13))
            .collect::<Vec<_>>()
            .join(",");
        sql(
            &mut session,
            &format!("INSERT INTO decimal_sample VALUES {decimal_values}"),
        );
    }
    drop(session);
    let db = engine.test_db();
    let snapshot = db.begin_read().unwrap();
    let schemas = {
        let view = View::Read(&snapshot, 0, None);
        let _access = view.column_access();
        ["default.sample", "default.decimal_sample"].map(|name| view.schema(name).unwrap())
    };
    drop(snapshot);
    for schema in &schemas {
        let mut blocks = 0;
        loop {
            match try_auto_seal_table(
                db,
                0,
                schema.id.unwrap(),
                &schema.primary,
                256,
                1,
                SealBudget {
                    max_rows: 256,
                    max_bytes: 1024 * 1024,
                    max_blocks: 1024,
                },
            )
            .unwrap()
            {
                Some(mvcc::CommitOutcome::Committed(_)) => blocks += 1,
                None => break,
                Some(
                    mvcc::CommitOutcome::Rejected(error) | mvcc::CommitOutcome::Unknown(error),
                ) => {
                    panic!("seal failed: {error}")
                }
            }
        }
        assert!(blocks >= 4);
    }
    let mut session = engine.session();
    for wanted in [9999, 7] {
        let statement =
            format!("SELECT SUM(wide_val * disc) FROM sample WHERE a={wanted} AND b=1 AND disc=1");
        let knobs = ExecutionKnobs {
            disable_block_pruning: true,
            ..Default::default()
        };
        let guard = with_knobs(knobs);
        reset_stats();
        let actual = sql(&mut session, &statement).rows;
        let filtered = snapshot_stats();
        drop(guard);
        let guard = with_knobs(ExecutionKnobs {
            disable_batch_aggregate: true,
            ..knobs
        });
        reset_stats();
        // The equivalent arithmetic term keeps this reference outside the
        // early-filter classifier and forces all projected columns to load.
        let expected = sql(&mut session, &format!("{statement} AND a+0>=0")).rows;
        let baseline = snapshot_stats();
        drop(guard);
        assert_eq!(actual, expected);
        assert_eq!(
            actual,
            vec![vec![if wanted == 7 {
                Cell::Int(91)
            } else {
                Cell::Null
            }]]
        );
        assert!(filtered.blocks_total >= 4);
        assert!(
            filtered.column_bytes_read < baseline.column_bytes_read,
            "wanted={wanted} filtered={} baseline={}",
            filtered.column_bytes_read,
            baseline.column_bytes_read
        );
        eprintln!(
            "late SQL wanted={wanted} blocks={} filtered_bytes={} baseline_bytes={}",
            filtered.blocks_total, filtered.column_bytes_read, baseline.column_bytes_read
        );
        let statement = format!("SELECT wide_val FROM sample WHERE a={wanted} AND b=1 AND disc=1");
        let guard = with_knobs(knobs);
        reset_stats();
        let actual = sql(&mut session, &statement).rows;
        let filtered = snapshot_stats();
        reset_stats();
        let expected = sql(&mut session, &format!("{statement} AND a+0>=0")).rows;
        let baseline = snapshot_stats();
        drop(guard);
        assert_eq!(actual, expected);
        assert!(filtered.column_bytes_read < baseline.column_bytes_read);
        eprintln!(
            "late SQL rows wanted={wanted} filtered_bytes={} baseline_bytes={}",
            filtered.column_bytes_read, baseline.column_bytes_read
        );
        let statement =
            format!("SELECT wide_val, (SELECT 1) FROM sample WHERE a={wanted} AND b=1 AND disc=1");
        let guard = with_knobs(knobs);
        reset_stats();
        let actual = sql(&mut session, &statement).rows;
        let with_subquery = snapshot_stats();
        reset_stats();
        let expected = sql(&mut session, &format!("{statement} AND a+0>=0")).rows;
        let baseline = snapshot_stats();
        drop(guard);
        assert_eq!(actual, expected);
        assert_eq!(with_subquery.column_bytes_read, baseline.column_bytes_read);
    }
    for wanted in [9999, 7] {
        let statement = format!(
            "SELECT SUM(wide_val * disc) FROM decimal_sample WHERE day_col=DATE '2020-01-01' AND disc=1.00 AND flag={wanted}"
        );
        let knobs = ExecutionKnobs {
            disable_block_pruning: true,
            ..Default::default()
        };
        let guard = with_knobs(knobs);
        reset_stats();
        let actual = sql(&mut session, &statement).rows;
        let filtered = snapshot_stats();
        drop(guard);
        let guard = with_knobs(ExecutionKnobs {
            disable_batch_aggregate: true,
            ..knobs
        });
        reset_stats();
        let expected = sql(&mut session, &format!("{statement} AND flag+0>=0")).rows;
        let baseline = snapshot_stats();
        drop(guard);
        assert_eq!(actual, expected);
        assert!(
            filtered.column_bytes_read < baseline.column_bytes_read,
            "decimal wanted={wanted} filtered={} baseline={}",
            filtered.column_bytes_read,
            baseline.column_bytes_read
        );
        eprintln!(
            "late SQL decimal wanted={wanted} filtered_bytes={} baseline_bytes={}",
            filtered.column_bytes_read, baseline.column_bytes_read
        );
    }
    sql(&mut session, "INSERT INTO sample VALUES (9999,1,1,123)");
    let statement = "SELECT SUM(wide_val * disc) FROM sample WHERE a=9999 AND b=1 AND disc=1";
    assert_eq!(
        sql(&mut session, statement).rows,
        vec![vec![Cell::Int(123)]]
    );
    sql(&mut session, "BEGIN");
    sql(&mut session, "UPDATE sample SET a=9999 WHERE a=7");
    assert_eq!(
        sql(&mut session, statement).rows,
        vec![vec![Cell::Int(214)]]
    );
    sql(&mut session, "DELETE FROM sample WHERE a=9999");
    assert_eq!(sql(&mut session, statement).rows, vec![vec![Cell::Null]]);
    sql(&mut session, "ROLLBACK");
    assert_eq!(
        sql(&mut session, statement).rows,
        vec![vec![Cell::Int(123)]]
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn sealed_sql_scan_and_composite_three_table_join() {
    let _legacy = crate::execute::route::with_legacy_mode();
    use crate::engine::Engine;
    use crate::kv::{Database, ReadableDatabase};
    use crate::storage::column_layout::{SealBudget, try_auto_seal_table};
    use crate::storage::column_mvcc::CommitOutcome;
    use crate::storage::{DATABASE_FILE, View};
    let path = std::env::temp_dir().join(format!(
        "mors-column-large-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = Engine::open_column_candidate(&path).unwrap();
    let mut session = engine.session();
    let sql = |session: &mut crate::engine::Session, statement: &str| {
        session
            .execute(statement, &[], false)
            .unwrap_or_else(|e| panic!("{statement}: {e:?}"))
    };
    sql(&mut session, "CREATE TABLE customer(id INT PRIMARY KEY)");
    sql(
        &mut session,
        "CREATE TABLE orders(oid INT, cid INT, PRIMARY KEY(oid,cid))",
    );
    sql(
        &mut session,
        "CREATE TABLE lineitem(oid INT, line INT, v INT, PRIMARY KEY(oid,line))",
    );
    sql(
        &mut session,
        "CREATE TABLE point_sample(id INT PRIMARY KEY, k INT, c VARCHAR(120), pad VARCHAR(60))",
    );
    sql(
        &mut session,
        "INSERT INTO point_sample VALUES (1,42,'payload','padding')",
    );
    for (table, count) in [("customer", 1500), ("orders", 15000), ("lineitem", 60000)] {
        for start in (0..count).step_by(250) {
            let rows = (start..(start + 250).min(count))
                .map(|i| match table {
                    "customer" => format!("({i})"),
                    "orders" => format!("({i},{})", i / 10),
                    _ => format!("({},{},1)", i / 2, i % 2),
                })
                .collect::<Vec<_>>()
                .join(",");
            sql(&mut session, &format!("INSERT INTO {table} VALUES {rows}"));
        }
    }
    drop(session);
    drop(engine);
    let db = Database::builder().open(path.join(DATABASE_FILE)).unwrap();
    db.enable_column_candidate();
    let snapshot = db.begin_read().unwrap();
    let schemas = {
        let view = View::Read(&snapshot, 0, None);
        let _access = view.column_access();
        ["customer", "orders", "lineitem", "point_sample"]
            .map(|name| view.schema(&format!("default.{name}")).unwrap())
    };
    drop(snapshot);
    let mut blocks = 0;
    for schema in &schemas {
        loop {
            let outcome = try_auto_seal_table(
                &db,
                0,
                schema.id.unwrap(),
                &schema.primary,
                256,
                1,
                SealBudget {
                    max_rows: 256,
                    max_bytes: 1024 * 1024,
                    max_blocks: 1024,
                },
            )
            .unwrap();
            match outcome {
                Some(CommitOutcome::Committed(_)) => blocks += 1,
                None => break,
                Some(CommitOutcome::Rejected(error) | CommitOutcome::Unknown(error)) => {
                    panic!("seal failed: {error}")
                }
            }
        }
    }
    let snapshot = db.begin_read().unwrap();
    let read = mvcc::ReadView::borrow_snapshot(&snapshot).unwrap();
    for schema in &schemas {
        let inputs =
            layout::scan_inputs(&read, 0, schema.id.unwrap(), 100_000, 16 * 1024 * 1024).unwrap();
        assert!(inputs.deltas.is_empty());
    }
    let lineitem_catalog = catalog::catalog_snapshot(&snapshot, 0, schemas[2].id.unwrap()).unwrap();
    assert!(lineitem_catalog.block_count >= 2);
    let mut pages = lineitem_catalog.block_pages();
    let mut lineitem_bytes = 0u64;
    loop {
        let page = pages.next_page(128).unwrap();
        if page.is_empty() {
            break;
        }
        lineitem_bytes += page.iter().map(|block| block.encoded_bytes).sum::<u64>();
    }
    assert!(lineitem_bytes > 128 * 1024);
    let root = snapshot.column_object_root().unwrap();
    let total: u64 = std::fs::read_dir(root)
        .unwrap()
        .map(|e| e.unwrap().metadata().unwrap().len())
        .sum();
    assert!(total >= lineitem_bytes);
    drop(read);
    drop(snapshot);
    drop(db);
    let engine = Engine::open_column_candidate(&path).unwrap();
    let mut session = engine.session();
    layout::POINT_COLUMN_TRACE.with(|trace| trace.borrow_mut().clear());
    assert_eq!(
        sql(&mut session, "SELECT k FROM point_sample WHERE id=1").rows,
        vec![vec![Cell::Int(42)]]
    );
    layout::POINT_COLUMN_TRACE.with(|trace| assert_eq!(&*trace.borrow(), &[0, 1, 2, 3]));
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*), SUM(v) FROM lineitem").rows,
        vec![vec![Cell::Int(60000), Cell::Int(60000)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT COUNT(*), SUM(v) FROM lineitem WHERE oid < 100"
        )
        .rows,
        vec![vec![Cell::Int(200), Cell::Int(200)]]
    );
    let started = std::time::Instant::now();
    assert_eq!(
        sql(
            &mut session,
            "SELECT line, COUNT(*), SUM(v) FROM lineitem WHERE oid < 20000 GROUP BY line ORDER BY line"
        )
        .rows,
        vec![
            vec![Cell::Int(0), Cell::Int(20000), Cell::Int(20000)],
            vec![Cell::Int(1), Cell::Int(20000), Cell::Int(20000)],
        ]
    );
    println!(
        "sealed 60000-row filter/group aggregate: {:?}",
        started.elapsed()
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT line, COUNT(*), COUNT(*) FROM lineitem WHERE oid < 20000 GROUP BY line ORDER BY line"
        )
        .rows,
        vec![
            vec![Cell::Int(0), Cell::Int(20000), Cell::Int(20000)],
            vec![Cell::Int(1), Cell::Int(20000), Cell::Int(20000)],
        ]
    );
    crate::join::BATCH_PROBE_TRACE.with(|trace| *trace.borrow_mut() = (0, 0, 0));
    let started = std::time::Instant::now();
    let rows = sql(&mut session, "SELECT c.id, SUM(l.v) FROM customer c JOIN orders o ON c.id=o.cid JOIN lineitem l ON o.oid=l.oid WHERE c.id<100 GROUP BY c.id ORDER BY c.id LIMIT 10").rows;
    let expected = (0..10)
        .map(|i| vec![Cell::Int(i), Cell::Int(20)])
        .collect::<Vec<_>>();
    assert_eq!(rows, expected);
    assert!(crate::join::BATCH_PROBE_TRACE.with(|trace| trace.borrow().0) > 0);
    println!(
        "sealed SQL join: {blocks} manual seals, {total} bytes, {:?}",
        started.elapsed()
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

use super::*;
use crate::kv::{Database, ReadableDatabase};
use crate::storage::{column_catalog as catalog, column_layout as layout, column_mvcc as mvcc};
use crate::types::{Cell, Field, Schema};

#[test]
fn many_object_blocks_stream_under_per_block_budget() {
    use crate::storage::{column_format as format, column_objects};
    let dir = std::env::temp_dir().join(format!(
        "mors-stream-blocks-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let db = Database::builder().create(&dir).unwrap();
    let publisher = mvcc::Publisher::open(&db).unwrap();
    let field: Field =
        serde_json::from_value(serde_json::json!({"name":"v","kind":"Int","nullable":false}))
            .unwrap();
    let wide: Field =
        serde_json::from_value(serde_json::json!({"name":"wide","kind":"Text","nullable":false}))
            .unwrap();
    let amount: Field = serde_json::from_value(serde_json::json!({
        "name":"amount", "kind":{"Decimal":[15,2]}, "nullable":true
    }))
    .unwrap();
    let schema: Schema =
        serde_json::from_value(serde_json::json!({"fields":[field, wide, amount],"primary":null}))
            .unwrap();
    let cs = catalog::SchemaVersion::new(1, schema.fields.clone(), vec![]).unwrap();
    let snapshot = db.begin_read().unwrap();
    let objects =
        column_objects::ColumnObjects::open(snapshot.create_column_object_root().unwrap()).unwrap();
    let mut total_bytes = 0usize;
    assert!(matches!(
        publisher.publish(1, None, None, |tx, seq| {
            catalog::create(tx, 1, 2, &cs)?;
            let mut blocks = Vec::new();
            for id in 1..=100u64 {
                let values: Vec<_> = (0..64)
                    .map(|i| Cell::Int(((id - 1) * 64 + i) as i64))
                    .collect();
                let ids: Vec<_> = (0..64).map(|i| Cell::UInt((id - 1) * 64 + i + 1)).collect();
                let versions = vec![Cell::UInt(seq); 64];
                let wide = vec![Cell::Text("wide-payload-".repeat(20)); 64];
                let amounts: Vec<_> = (0..64)
                    .map(|i| {
                        if i % 2 == 0 {
                            Cell::Decimal("1.23".into())
                        } else {
                            Cell::Null
                        }
                    })
                    .collect();
                let encoded = [
                    format::encode_column(&crate::types::Kind::Uint64, 1, &ids)
                        .unwrap()
                        .bytes,
                    format::encode_column(&crate::types::Kind::Uint64, 1, &versions)
                        .unwrap()
                        .bytes,
                    format::encode_column(&crate::types::Kind::Int, 1, &values)
                        .unwrap()
                        .bytes,
                    format::encode_column(&crate::types::Kind::Text, 1, &wide)
                        .unwrap()
                        .bytes,
                    format::encode_column(&crate::types::Kind::Decimal(15, 2), 1, &amounts)
                        .unwrap()
                        .bytes,
                ];
                let columns: Vec<_> = encoded
                    .iter()
                    .enumerate()
                    .map(|(i, bytes)| (id, i as u32, bytes.as_slice()))
                    .collect();
                let ranges = objects.persist(id, &columns, 100_000)?;
                catalog::mark_object_block(tx, 1, 2, id)?;
                let mut refs = Vec::new();
                for range in ranges {
                    total_bytes += range.len as usize;
                    tx.column_put(
                        format::column_key(1, 2, id, range.column_id),
                        catalog::encode_object_location(&catalog::ObjectLocation {
                            object_id: range.object_id,
                            block_id: id,
                            column_id: range.column_id,
                            offset: range.offset,
                            len: range.len,
                            checksum: range.checksum,
                            directory_index: range.directory_index,
                        })?,
                    )?;
                    refs.push(catalog::ColumnRef {
                        column_id: range.column_id,
                        bytes: range.len,
                        checksum: range.checksum,
                    });
                }
                blocks.push(catalog::BlockMeta {
                    block_id: id,
                    schema_version: 1,
                    rows: 64,
                    encoded_bytes: refs.iter().map(|r| r.bytes).sum(),
                    block_indexed: false,
                    primary_columns: Vec::new(),
                    min_row_id: None,
                    max_row_id: None,
                    min_sort_key: None,
                    max_sort_key: None,
                    coverage_token: None,
                    statistics: None,
                    filter: None,
                    column_statistics: vec![],
                    columns: refs,
                });
            }
            catalog::publish(tx, 1, 2, 0, &cs, &blocks)
        }),
        mvcc::CommitOutcome::Committed(1)
    ));
    let view = publisher.read_view().unwrap();
    let cancel = AtomicBool::new(false);
    let mut count = 0usize;
    let mut sum = 0i64;
    let budget = 40_000;
    assert!(total_bytes > budget);
    scan(
        &view,
        1,
        2,
        ScanRequest {
            schema: &schema,
            projection: &[true, false, false],
            predicate_columns: &[true, false, false],
            inputs: &ScanInputs::default(),
            budget,
            cancel: &cancel,
        },
        |_| Ok(true),
        |row| Ok(matches!(row[0], Cell::Int(n) if n % 2 == 0)),
        |batch| {
            for i in 0..batch.rows() {
                if let Cell::Int(n) = batch.row(i).value(0)?.into_cell() {
                    count += 1;
                    sum += n;
                }
            }
            Ok(true)
        },
    )
    .unwrap();
    assert_eq!(count, 3200);
    assert_eq!(sum, 3200 * 3199);
    let no_deltas = ScanInputs::default();
    let request = || ScanRequest {
        schema: &schema,
        projection: &[false, true, true],
        predicate_columns: &[true, false, false],
        inputs: &no_deltas,
        budget: 100_000,
        cancel: &cancel,
    };
    let trace = scan(
        &view,
        1,
        2,
        request(),
        |_| Ok(true),
        |_| Ok(false),
        |_| panic!("empty selection must not emit"),
    )
    .unwrap();
    assert_eq!(trace.blocks.len(), 100);
    assert_eq!(trace.columns.len(), 300);
    assert!(
        trace
            .columns
            .iter()
            .all(|(_, column)| *column != 3 && *column != 4)
    );

    let mut selected = 0;
    let trace = scan(
        &view,
        1,
        2,
        request(),
        |_| Ok(true),
        |row| Ok(matches!(row[0], Cell::Int(n) if n % 64 == 0)),
        |batch| {
            for row in 0..batch.rows() {
                assert_eq!(
                    batch.row(row).value(1)?.into_cell(),
                    Cell::Text("wide-payload-".repeat(20))
                );
                assert_eq!(
                    batch.row(row).value(2)?.into_cell(),
                    Cell::Decimal("1.23".into())
                );
                selected += 1;
            }
            Ok(true)
        },
    )
    .unwrap();
    assert_eq!(selected, 100); // one of 64 rows per object block
    assert_eq!(
        trace.columns.iter().filter(|(_, col)| *col == 3).count(),
        100
    );
    assert_eq!(
        trace.columns.iter().filter(|(_, col)| *col == 4).count(),
        100
    );
    drop(view);
    drop(snapshot);
    drop(objects);
    drop(db);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn rocks_scan_point_private_and_pruned_blocks_share_identity() {
    let dir = std::env::temp_dir().join(format!(
        "mors-read-identity-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    {
        let db = Database::builder().create(&dir).unwrap();
        let publisher = mvcc::Publisher::open(&db).unwrap();
        let fields: Vec<Field> = ["k", "v"]
            .into_iter()
            .map(|name| {
                serde_json::from_value(
                    serde_json::json!({"name":name,"kind":"Int","nullable":false}),
                )
                .unwrap()
            })
            .collect();
        let schema: Schema =
            serde_json::from_value(serde_json::json!({"fields":fields,"primary":null})).unwrap();
        let cs = catalog::SchemaVersion::new(1, schema.fields.clone(), vec![]).unwrap();
        assert!(matches!(
            publisher.publish(1, None, None, |tx, _| catalog::create(tx, 1, 2, &cs)),
            mvcc::CommitOutcome::Committed(_)
        ));
        let commit = |txid, id, expected, value: Option<i64>| match publisher.publish(
            txid,
            None,
            None,
            |tx, seq| {
                layout::commit_row(
                    tx,
                    1,
                    2,
                    None,
                    seq,
                    layout::RowMutation {
                        row_id: id,
                        expected,
                        sort_key: vec![],
                        row: value.map(|v| vec![Cell::Int(v), Cell::Int(v * 10)]),
                    },
                )
            },
        ) {
            mvcc::CommitOutcome::Committed(seq) => seq,
            _ => panic!("commit failed"),
        };
        let a = commit(2, 1, None, Some(1));
        let b = commit(3, 2, None, Some(2));
        let before_seal = publisher.read_view().unwrap();
        let candidate = layout::prepare_seal(
            &before_seal,
            1,
            2,
            10,
            &[],
            &[(1, a), (2, b)],
            layout::SealBudget {
                max_rows: 10,
                max_bytes: 65536,
                max_blocks: 10,
            },
        )
        .unwrap();
        assert!(matches!(
            layout::publish_seal(db.begin_write().unwrap(), 4, 99, candidate),
            mvcc::CommitOutcome::Committed(_)
        ));
        let sealed = publisher.read_view().unwrap();
        let c = commit(5, 3, None, Some(3));
        let updated = commit(6, 1, Some(a), Some(9));
        let view = publisher.read_view().unwrap();
        let private = [
            PrivateRow {
                row_id: 1,
                begin_seq: Some(updated),
                row: Some(vec![Cell::Int(99), Cell::Int(990)]),
            },
            PrivateRow {
                row_id: 2,
                begin_seq: Some(b),
                row: None,
            },
            PrivateRow {
                row_id: 4,
                begin_seq: None,
                row: Some(vec![Cell::Int(99), Cell::Int(991)]),
            },
        ];
        // A callback can stop a scan while the next oversized row is pending.
        for private_mode in [false, true] {
            for cancel_mode in [false, true] {
                let cancel = AtomicBool::new(false);
                let stop = AtomicBool::new(false);
                let small = vec![Cell::Int(1), Cell::Int(10)];
                let large = vec![Cell::Text("x".repeat(4096)), Cell::Int(20)];
                let mut bounded_inputs = ScanInputs::default();
                let mut private_rows = Vec::new();
                if private_mode {
                    private_rows.push(PrivateRow {
                        row_id: 100,
                        begin_seq: None,
                        row: Some(small),
                    });
                    private_rows.push(PrivateRow {
                        row_id: 101,
                        begin_seq: None,
                        row: Some(large),
                    });
                } else {
                    bounded_inputs.deltas.push(DeltaRow {
                        row_id: 100,
                        begin_seq: a,
                        row: Some(small),
                    });
                    bounded_inputs.deltas.push(DeltaRow {
                        row_id: 101,
                        begin_seq: a,
                        row: Some(large),
                    });
                }
                let mut emits = 0;
                let mut wide_calls = 0;
                let result = scan_rows_impl(
                    &view,
                    1,
                    2,
                    ScanRowsRequest {
                        scan: ScanRequest {
                            schema: &schema,
                            projection: &[true, true],
                            predicate_columns: &[false, false],
                            inputs: &bounded_inputs,
                            budget: 1_000_000,
                            cancel: &cancel,
                        },
                        private: &private_rows,
                        target: None,
                    },
                    |_| Ok(false),
                    |_| Ok(true),
                    |_, _| {
                        emits += 1;
                        if cancel_mode {
                            cancel.store(true, std::sync::atomic::Ordering::Release);
                        } else {
                            stop.store(true, std::sync::atomic::Ordering::Release);
                        }
                        Ok(true)
                    },
                    None,
                    None,
                    Some(&stop),
                    None,
                    None,
                    Some((512, &mut |_, _| {
                        wide_calls += 1;
                        Ok(true)
                    })),
                    None,
                );
                if cancel_mode {
                    assert_eq!(result.unwrap_err().code, 1317);
                } else {
                    assert!(result.is_ok());
                }
                assert_eq!(emits, 1);
                assert_eq!(wide_calls, 0);
            }
        }
        let run = |v: &mvcc::ReadView<'_>, private: &[PrivateRow], target, filter: i64, budget| {
            let inputs = layout::scan_inputs(v, 1, 2, 100, 1_000_000).unwrap();
            let cat = catalog::catalog_snapshot(v.snapshot(), 1, 2).unwrap();
            let prune = PrunePredicate {
                column_id: cat.schema.columns[0].id,
                kind: crate::types::Kind::Int,
                op: PruneOp::Eq(Cell::Int(filter)),
            };
            let mut out = Vec::new();
            let trace = scan_rows(
                v,
                1,
                2,
                ScanRowsRequest {
                    scan: ScanRequest {
                        schema: &schema,
                        projection: &[false, true],
                        predicate_columns: &[true, false],
                        inputs: &inputs,
                        budget,
                        cancel: &AtomicBool::new(false),
                    },
                    private,
                    target,
                },
                |block| Ok(prune.may_match_block(block, &cat.schema)),
                |row| Ok(row[0] == Cell::Int(filter)),
                |batch, ids| {
                    assert_eq!(batch.rows(), ids.len());
                    for (i, id) in ids.iter().enumerate() {
                        out.push((*id, batch.row(i).value(1)?.into_cell()));
                    }
                    Ok(true)
                },
            );
            trace.map(|trace| (out, trace))
        };
        let (old, _) = run(&sealed, &[], None, 1, 1_000_000).unwrap();
        let cold = catalog::catalog_snapshot(sealed.snapshot(), 1, 2)
            .unwrap()
            .block_by_id(10)
            .unwrap();
        let first = cold
            .columns
            .iter()
            .find(|column| column.column_id == crate::storage::column_format::ROW_ID_COLUMN)
            .unwrap();
        let scratch = cold.rows as usize
            * (std::mem::size_of::<BaseVersion>()
                + 2 * std::mem::size_of::<u32>()
                + std::mem::size_of::<RowIdentity>());
        let error = run(&sealed, &[], None, 1, scratch + first.bytes as usize - 1).unwrap_err();
        assert_eq!(error.code, 1037);
        assert_eq!(error.message, "column scan budget exceeded");
        assert_eq!(
            old,
            vec![(
                RowIdentity {
                    row_id: 1,
                    begin_seq: Some(a)
                },
                Cell::Int(10)
            )]
        );
        let (hot, _) = run(&view, &[], None, 9, 1_000_000).unwrap();
        assert_eq!(
            hot,
            vec![(
                RowIdentity {
                    row_id: 1,
                    begin_seq: Some(updated)
                },
                Cell::Int(90)
            )]
        );
        let (private_scan, trace) = run(&view, &private, None, 99, 1_000_000).unwrap();
        assert!(trace.blocks.is_empty());
        assert_eq!(
            private_scan,
            vec![
                (
                    RowIdentity {
                        row_id: 1,
                        begin_seq: Some(updated)
                    },
                    Cell::Int(990)
                ),
                (
                    RowIdentity {
                        row_id: 4,
                        begin_seq: None
                    },
                    Cell::Int(991)
                )
            ]
        );
        assert_eq!(
            run(&view, &private, Some(1), 99, 1_000_000).unwrap().0,
            private_scan[..1]
        );
        assert!(
            run(&view, &private, Some(2), 2, 1_000_000)
                .unwrap()
                .0
                .is_empty()
        );
        assert_eq!(
            run(&view, &private, Some(3), 3, 1_000_000).unwrap().0,
            vec![(
                RowIdentity {
                    row_id: 3,
                    begin_seq: Some(c)
                },
                Cell::Int(30)
            )]
        );
        assert!(run(&sealed, &[], None, 1, 1).is_err());
        assert!(run(&view, &private, Some(1), 99, 1).is_err());
        let unordered = [
            PrivateRow {
                row_id: 2,
                begin_seq: Some(b),
                row: None,
            },
            PrivateRow {
                row_id: 1,
                begin_seq: Some(a),
                row: None,
            },
        ];
        assert!(run(&view, &unordered, None, 1, 1_000_000).is_err());
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn scan_column_date_payload_and_budget_accounting() {
    use crate::storage::column_format as format;
    use crate::types::Kind;

    let cells = vec![
        Cell::Date("1998-09-02".to_string()),
        Cell::Null,
        Cell::Date("2026-11-28".to_string()),
    ];
    let encoded = format::encode_column(&Kind::Date, 1, &cells).unwrap();
    let decoded =
        format::decode_fixed_column_bounded(&Kind::Date, 1, &encoded.bytes, 1_000_000).unwrap();
    let col = ScanColumn::Fixed(decoded);
    assert_eq!(col.payload(0).unwrap(), 10);
    assert_eq!(col.payload(1).unwrap(), 0);
    assert_eq!(col.payload(2).unwrap(), 10);

    let legacy = vec![Cell::Date("legacy-date-text-value".to_string())];
    let legacy_encoded = format::encode_column(&Kind::Date, 1, &legacy).unwrap();
    let legacy_decoded =
        format::decode_fixed_column_bounded(&Kind::Date, 1, &legacy_encoded.bytes, 1_000_000)
            .unwrap();
    let legacy_col = ScanColumn::Fixed(legacy_decoded);
    assert_eq!(
        legacy_col.payload(0).unwrap(),
        "legacy-date-text-value".len()
    );

    let exact_one_row =
        (2 * std::mem::size_of::<RowIdentity>() + std::mem::size_of::<crate::types::Cell>() + 10)
            * 2;
    let mut used = 0usize;
    charge_batch_sizes(&mut used, exact_one_row, std::iter::once(col.payload(0))).unwrap();
    assert_eq!(used, exact_one_row);
    let mut tight = 0usize;
    let err = charge_batch_sizes(
        &mut tight,
        exact_one_row - 1,
        std::iter::once(col.payload(0)),
    )
    .unwrap_err();
    assert!(err.message.contains("budget"));
}
